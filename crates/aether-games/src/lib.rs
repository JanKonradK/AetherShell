//! PC game discovery (Steam, Epic, HoYoPlay, Kuro, Perfect World, Hypergryph, GOG, Xbox, Riot,
//! Battle.net, EA, Ubisoft, plus Unreal / Unity / GDK / publisher heuristics), direct game
//! launches (no developer launcher, `RunAsInvoker` or opt-in prompt-free admin tasks),
//! frame-pacing statistics, and RTSS cap helpers.

pub mod discovery;
pub mod launch;
pub mod pacing;
pub mod pe;
pub mod rtss;

pub use discovery::{
    discover_games, engine_marker, enrich, has_kernel_anticheat, nte_game_from_dir, package_family_name,
    parse_epic_manifest, parse_kuro_command_cache, parse_steam_library_vdf, parse_steam_manifest_acf,
    parse_xbox_game_config, parse_xbox_identity, resolve_launch_target, SteamManifest,
};
pub use launch::{
    execute, launcher_route, open_launcher, plan_direct, plan_for_target, plan_launch, register_prompt_free,
    unregister_prompt_free, LaunchPlan, LaunchRoute,
};
pub use pacing::FramePacerMonitor;
pub use rtss::{
    primary_refresh_hz, read_profile_cap, read_rtss_profiles_live, recommended_fps_cap, rtss_install_dir,
    rtss_live_from_dir, upsert_rtss_profile_ini,
};
