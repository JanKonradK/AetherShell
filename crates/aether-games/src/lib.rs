//! PC game discovery (Steam, Epic, HoYoPlay, Kuro, Hypergryph, GOG, Xbox, Riot, Battle.net, EA, Ubisoft),
//! direct-launch resolution, frame-pacing statistics, and RTSS cap helpers.

pub mod discovery;
pub mod pacing;
pub mod rtss;

pub use discovery::{
    discover_games, parse_epic_manifest, parse_steam_library_vdf, parse_steam_manifest_acf,
    parse_xbox_game_config, resolve_launch_target, SteamManifest,
};
pub use pacing::FramePacerMonitor;
pub use rtss::{
    primary_refresh_hz, read_profile_cap, read_rtss_profiles_live, recommended_fps_cap, rtss_install_dir,
    rtss_live_from_dir, upsert_rtss_profile_ini,
};
