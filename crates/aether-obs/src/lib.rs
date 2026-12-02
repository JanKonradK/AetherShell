//! OBS Studio WebSocket v5 controller, game scripts, and input overlay poller for AetherShell.

mod config_discovery;
mod controller;
mod crypto;
mod game;
mod input_poll;
mod launch;
mod scripts;
mod ws;

pub use config_discovery::{
    discover_output_dirs, discover_profiles, discover_scene_collections, parse_basic_ini,
    ObsOutputDirs,
};
pub use controller::ObsController;
pub use game::match_game_profile;
pub use input_poll::poll_input_overlay;
pub use scripts::run_companion_script;
