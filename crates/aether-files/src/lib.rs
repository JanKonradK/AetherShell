//! Native fast file indexer, terminal/file-manager launchers, and recent/favorites scanner for AetherShell.

pub mod everything;
pub mod index;
pub mod launchers;
pub mod listing;
pub mod scanner;
pub mod share;
pub mod thumbs;
mod util;

pub use everything::{
    is_everything_running, query_everything, query_everything_sorted, resolve_everything_exe, start_everything,
};
pub use index::{
    global_index, init_global_index, readonly_index, FileHit, FileIndex, FileIndexHandle, FileIndexStatus, IndexPhase,
};
pub use launchers::{
    detect_file_managers, detect_terminals, file_manager_display_name, open_in_file_manager, open_terminal,
    FILE_MANAGER_CANDIDATES,
};
pub use scanner::{default_favorites, list_downloads, list_recent_media, scan_files_hub, scan_recent_dir};
pub use share::localsend_share_args;
