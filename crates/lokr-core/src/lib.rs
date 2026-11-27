//! lokr-core: the archive engine (Phase 2) and the config and logging shared by both bins.
//! No sockets, no prompts.

#![deny(clippy::unwrap_used)]

pub mod config;
pub mod logging;

pub use config::Config;
