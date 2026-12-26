//! Shared Direct2D / DirectWrite / ULW UI core, widgets, shadows, icons, motion & layout solver.

pub mod bar_layout;
pub mod com;
pub mod diag;
pub mod dirty;
pub mod dwm;
pub mod frost;
pub mod gfx;
pub mod high_contrast;
pub mod icons;
pub mod motion;
pub mod overlay;
pub mod pacer;
pub mod present;
pub mod scene;
pub mod shadow;
pub mod text_input;
pub mod uia;
pub mod widgets;

pub use aether_types::{ActionId, DesignTokens};
pub use icons::draw_aether_mark;
pub use overlay::joint::{Joint, Side};
pub use overlay::popover::{Anchor, PopoverHost};
pub use overlay::OverlayEvent;
pub use dirty::{Dirty, DirtyTracker};
pub use present::RetainedSurface;
pub use motion::{AuraBloom, AuraFrame};
pub use text_input::TextInput;
