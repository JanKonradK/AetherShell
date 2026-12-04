//! Aether Video: the `--video <file>` role, one process per window.
//!
//! Media Foundation Source Reader (software transforms, no D3D manager) feeds RGB32 frames and
//! float PCM; WASAPI shared mode is the master clock. Every MF / AVRT flat function goes through
//! [`mf_dyn`] (`LoadLibraryExW` + `GetProcAddress`), so linking this crate into `aether-shell.exe`
//! adds no `mfplat` / `mfreadwrite` / `avrt` import (PE-import gate, CI grep gate).
//!
//! Module ownership after v6.0-M3-W0 (this file and `Cargo.toml` are frozen):
//! - pipeline (W1A): [`mf_dyn`], [`source`], [`audio`], [`clock`], [`sync`], [`stretch`], [`player`];
//! - UI (W1B): [`ui`], [`hud`], [`srt`], [`playlist`], [`smtc`], [`host`] — through the
//!   [`player::Player`] facade only.

// Manifest dependencies used only by W1 modules (the manifest is frozen after W0).
use aether_config as _;
use aether_files as _;
use aether_oleio as _;
use aether_system as _;
use aether_types as _;
use aether_ui as _;
use chrono as _;
use dirs as _;
use image as _;
use parking_lot as _;
use serde as _;
use serde_json as _;
use windows_core as _;

pub mod audio;
pub mod clock;
pub mod host;
pub mod hud;
pub mod mf_dyn;
pub mod player;
pub mod playlist;
pub mod smtc;
pub mod source;
pub mod srt;
pub mod stretch;
pub mod sync;
pub mod ui;

pub use host::run_role;
pub use player::{FrameRef, OpenError, Player, PlayerState, VideoInfo};
