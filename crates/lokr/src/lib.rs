//! The `lokr` CLI's library half: the socket client and the password sources. The bins stay thin.

#![deny(clippy::unwrap_used)]

pub mod args;
pub mod client;
pub mod password;
