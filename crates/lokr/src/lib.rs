//! The `lokr` CLI's library half: the socket client, the password sources, and `add`'s,
//! `checkin`'s, `rm`'s, `mv`'s and `get`'s output. The bins stay thin.

#![deny(clippy::unwrap_used)]

pub mod added;
pub mod args;
pub mod checkin;
pub mod client;
pub mod duration;
pub mod got;
pub mod help;
pub mod moved;
pub mod output;
pub mod password;
pub mod removed;
pub mod service;
pub mod time;
