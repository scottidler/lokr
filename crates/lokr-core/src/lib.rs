//! lokr-core: the archive engine (Phase 2) and the config and logging shared by both bins.
//! No sockets, no prompts.

#![deny(clippy::unwrap_used)]

pub mod collision;
pub mod config;
pub mod digest;
pub mod display;
pub mod engine;
pub mod entry;
pub mod identity;
pub mod logging;
pub mod names;
pub mod regular_file;
pub mod runtime;
#[cfg(feature = "testdata")]
pub mod testdata;

pub use config::Config;
