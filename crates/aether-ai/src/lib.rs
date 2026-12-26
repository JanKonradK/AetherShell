//! Multi-account AI usage and quota monitor for AetherShell.
//!
//! [`AiUsageCollector::collect`] may perform short blocking HTTPS calls (rate limited per
//! account), so it is meant to run on a background thread.

mod accounts;
mod aggregate;
mod collector;
pub mod http;
mod parse;
mod sources;
mod t3;
#[cfg(test)]
mod testutil;
mod timefmt;

pub use accounts::{accounts_file_path, ensure_accounts_template, has_accounts};
pub use collector::AiUsageCollector;
pub use http::{get, url_encode};
pub use timefmt::format_countdown;
