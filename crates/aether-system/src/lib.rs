//! System telemetry, audio, screenshots, gaming, productivity and window control
//! for AetherShell. No vendor GPU DLLs, no global keyboard hooks, no per-tick process handles.

pub mod app_identity;
pub mod assoc;
pub mod audio;
pub mod brightness;
pub mod census;
pub mod desktop_icons;
pub mod display;
pub mod folder_watch;
pub mod gaming;
pub mod gpu;
pub mod gpu_kmt;
pub mod host_freeze;
pub mod input_spi;
pub mod metrics;
pub mod notify_state;
pub mod policy;
pub mod power;
pub mod process;
pub mod productivity;
pub mod recycle;
mod reg;
pub mod rtss_shm;
pub mod screenshots;
pub mod shell_hook;
pub mod startup;
pub mod storage;
pub mod tray_icons;
pub mod wallpaper;
pub mod windows_ctl;

pub use aether_types::SystemSnapshot;
pub use audio::{
    cycle_keyboard_layout, cycle_keyboard_layout_for, get_audio, get_keyboard_layout, get_keyboard_layout_for,
    list_keyboard_layouts, media_next, media_play_pause, media_prev, set_keyboard_layout, set_volume, toggle_mute,
    KeyboardLayoutInfo,
};
pub use census::{Census, ProcLite};
pub use folder_watch::{CaptureEvent, DropKind, EntryChange, EntryEvent, FolderWatcher, WatchEvent, WatchMode};
pub use gaming::{
    detect_game_status, detect_game_status_with_census, invalidate_power_plan_cache, launch_rtss, launch_rtss_at,
    power_plan_name, rtss_exe_path, set_power_plan_balanced, set_power_plan_high_perf, toggle_game_mode,
    trim_idle_working_sets,
};
pub use gpu::{parse_rtss_shared, read_rtss_apps, GpuCollector, RtssEntry};
pub use gpu_kmt::{KmtGpu, KmtSample};
pub use rtss_shm::{FeedUpdate, RtssFrameFeed, RtssNative, RtssReader};
pub use input_spi::{
    current_display_mode, current_refresh_hz, get_enhance_pointer_precision, get_mouse_speed,
    get_wheel_scroll_lines, is_windows_dark_mode, list_refresh_rates, set_display_refresh,
    set_enhance_pointer_precision, set_mouse_speed, set_wheel_scroll_lines, set_windows_dark_mode,
    DisplayModeInfo, WHEEL_PAGESCROLL,
};
pub use metrics::{kill_process, snapshot_processes, MetricsCollector};
pub use productivity::{NotesStore, PomodoroTimer};
pub use screenshots::{
    convert_to_jpg, copy_image_to_clipboard, copy_path_to_clipboard, launch_game, load_folder_thumbs,
    open_file, resolve_screenshots_dir, reveal_in_file_pilot, ScreenshotStore, ThumbSize,
};
pub use windows_ctl::{
    move_active_to_other_monitor, snap_active_center, snap_active_left, snap_active_max,
    snap_active_right, toggle_active_topmost,
};

/// `CREATE_NO_WINDOW` flag for spawned console helpers (taskkill, PresentMon, `where`).
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;
