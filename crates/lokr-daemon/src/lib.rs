//! lokr-daemon: socket server, KeyStore, checkouts, watchers, hardening (Phases 3-7).

#![deny(clippy::unwrap_used)]

use eyre::{Result, bail};
use lokr_core::Config;

/// Run the daemon until it is told to stop.
pub fn run(config: &Config) -> Result<()> {
    log::debug!("run: {} watch entries", config.watch.len());
    bail!("not implemented")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn run_is_a_stub_that_errors() {
        let err = run(&Config::default()).unwrap_err();
        assert_eq!(err.to_string(), "not implemented");
    }
}
