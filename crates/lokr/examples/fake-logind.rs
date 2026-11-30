//! The fake logind for the bash scenarios: `fake-logind ADDRESS_FILE` starts a private bus with a
//! fake `org.freedesktop.login1` on it, writes the bus address to ADDRESS_FILE (the value for
//! `DBUS_SYSTEM_BUS_ADDRESS`), then waits for signals:
//!
//! - `SIGUSR1`: sleep then wake (`PrepareForSleep(true)`, wait for the delay inhibitors up to the
//!   delay max, `PrepareForSleep(false)`)
//! - `SIGUSR2`: lock this uid's session (`LockedHint` to true, as GNOME Shell does)
//! - `SIGHUP`: lock the other uid's session
//! - `SIGALRM`: `Session.Lock` on a session path with no object (an unreadable session)
//! - `SIGTERM` or `SIGINT`: exit; the bus goes away with it
//!
//! Built in its own cargo invocation and target dir (`otto scenarios`, `lib.sh`): it needs the
//! `lokr` dev-dependencies, which would turn on `lokr-daemon/test-seams` in the scenario daemon.

#[path = "../tests/common/logind.rs"]
mod logind;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use eyre::{Result, WrapErr, bail};
use nix::sys::signal::{SigSet, Signal};

use logind::{FakeLogind, OTHER_SESSION, OWN_SESSION};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let (Some(address_file), None) = (args.next(), args.next()) else {
        bail!("usage: fake-logind ADDRESS_FILE");
    };
    let address_file = PathBuf::from(address_file);

    // Blocked before any thread starts, so every thread inherits the mask and only the wait
    // below takes these signals.
    let mut signals = SigSet::empty();
    for signal in [
        Signal::SIGUSR1,
        Signal::SIGUSR2,
        Signal::SIGHUP,
        Signal::SIGALRM,
        Signal::SIGTERM,
        Signal::SIGINT,
    ] {
        signals.add(signal);
    }
    signals.thread_block().wrap_err("blocking the control signals")?;

    let fake = FakeLogind::start()?;
    write_address(&address_file, fake.address())?;
    eprintln!("fake-logind: serving on {}", fake.address());

    loop {
        let signal = signals.wait().wrap_err("waiting for a control signal")?;
        match signal {
            Signal::SIGUSR1 => {
                let released = fake.sleep_and_wake()?;
                eprintln!("fake-logind: slept and woke; delay inhibitors released in time: {released}");
            }
            Signal::SIGUSR2 => {
                fake.screen_lock(OWN_SESSION)?;
                eprintln!("fake-logind: locked session {OWN_SESSION} (uid {})", fake.uid());
            }
            Signal::SIGHUP => {
                fake.screen_lock(OTHER_SESSION)?;
                eprintln!("fake-logind: locked session {OTHER_SESSION} (uid {})", fake.uid() + 1);
            }
            Signal::SIGALRM => {
                fake.lock_signal(UNREADABLE_SESSION)?;
                eprintln!("fake-logind: Lock on session {UNREADABLE_SESSION}, which has no object");
            }
            _ => {
                eprintln!("fake-logind: {signal}, exiting");
                return Ok(());
            }
        }
    }
}

/// A session id no object answers for: reading its `User` fails.
const UNREADABLE_SESSION: &str = "nope";

/// Write the address whole: a reader polling for the file never sees half of it.
fn write_address(path: &Path, address: &str) -> Result<()> {
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    std::fs::write(&partial, format!("{address}\n")).wrap_err_with(|| format!("writing {}", partial.display()))?;
    std::fs::rename(&partial, path).wrap_err_with(|| format!("renaming {} to {}", partial.display(), path.display()))
}
