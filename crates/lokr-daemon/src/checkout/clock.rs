//! The wall clock checkouts expire by. Expiry compares wall-clock time with the manifest's
//! `expires-at`, so a checkout whose deadline passed while the machine was suspended expires on
//! the first tick after resume. The test build swaps in a clock the end-to-end tests can move.

use std::fmt;
use std::time::SystemTime;

pub trait Clock: Send + Sync + fmt::Debug {
    fn now(&self) -> SystemTime;
}

/// `SystemTime::now()`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Test-only: the system clock plus an offset in seconds read from a file on every call, so an
/// end-to-end test moves a running daemon's time forward by writing a number. A missing file is
/// an offset of 0; an unreadable one is logged and treated as 0.
#[cfg(feature = "test-seams")]
#[derive(Debug, Clone)]
pub struct OffsetFileClock {
    pub path: std::path::PathBuf,
}

#[cfg(feature = "test-seams")]
impl Clock for OffsetFileClock {
    fn now(&self) -> SystemTime {
        let offset = match std::fs::read_to_string(&self.path) {
            Ok(text) => text.trim().parse::<u64>().unwrap_or_else(|e| {
                log::error!("clock: offset file {} holds {text:?}: {e}", self.path.display());
                0
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => {
                log::error!("clock: cannot read offset file {}: {e}", self.path.display());
                0
            }
        };
        SystemTime::now() + std::time::Duration::from_secs(offset)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used)]
    use std::sync::Mutex;
    use std::time::Duration;

    use super::*;

    /// A clock tests set by hand.
    #[derive(Debug)]
    pub struct ManualClock(Mutex<SystemTime>);

    impl ManualClock {
        pub fn new() -> Self {
            Self(Mutex::new(SystemTime::now()))
        }

        pub fn advance(&self, by: Duration) {
            *self.0.lock().unwrap() += by;
        }
    }

    impl Clock for ManualClock {
        fn now(&self) -> SystemTime {
            *self.0.lock().unwrap()
        }
    }

    #[test]
    fn manual_clock_advances() {
        let clock = ManualClock::new();
        let before = clock.now();
        clock.advance(Duration::from_secs(60));
        assert_eq!(clock.now().duration_since(before).unwrap(), Duration::from_secs(60));
    }

    #[test]
    fn system_clock_is_now() {
        let before = SystemTime::now();
        let now = SystemClock.now();
        assert!(now >= before);
    }

    #[cfg(feature = "test-seams")]
    #[test]
    fn offset_file_clock_adds_the_file_offset() {
        let dir = tempfile::tempdir().unwrap();
        let clock = OffsetFileClock {
            path: dir.path().join("clock"),
        };
        let base = clock.now();
        std::fs::write(&clock.path, "7200\n").unwrap();
        let moved = clock.now();
        assert!(moved.duration_since(base).unwrap() >= Duration::from_secs(7200));
        std::fs::write(&clock.path, "garbage").unwrap();
        assert!(clock.now().duration_since(base).unwrap() < Duration::from_secs(7200));
    }
}
