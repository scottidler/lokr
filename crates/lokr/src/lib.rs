//! The `lokr` CLI's library half: the socket client, the password sources, and `add`'s and `rm`'s
//! output. The bins stay thin.

#![deny(clippy::unwrap_used)]

pub mod added;
pub mod args;
pub mod client;
pub mod output;
pub mod password;
pub mod removed;
pub mod time;
