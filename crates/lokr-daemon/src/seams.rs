//! Failure-injection seams for `add` (the engine's write hooks plus two points in the source
//! delete), `checkout` (a point after each extracted file, one before the checkout is registered,
//! one before an expiry resolves its key, and one before a write-back's rename) and `unlock` (a point before its checks), and the clock
//! checkouts expire by.
//! Production passes [`AddSeams::none`], [`CheckoutSeams::none`], no unlock seam and the system
//! clock. The
//! `test-seams` cargo feature, enabled only by the `lokr` package's dev-dependency, compiles in
//! the env readers: the end-to-end tests point `LOKR_TEST_SEAM_HOOK` at a script the daemon runs
//! at each point, `LOKR_TEST_CLOCK` at a file holding a clock offset in seconds, and
//! `LOKR_TEST_WATCH_SEAM` at a directory whose `mute` and `rescan` files drop the watchers' events
//! and inject a notify `Rescan`. A release build has no code that reads any of them.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lokr_core::engine::{PathHook, WriteHooks};

pub use crate::checkout::CheckoutSeams;
use crate::checkout::clock::{Clock, SystemClock};

/// Runs with the source path and its private delete name, after the rename to that name.
pub type StageHook = Box<dyn Fn(&Path, &Path) -> io::Result<()> + Send + Sync>;

#[derive(Default)]
pub struct AddSeams {
    /// Passed to the engine's write.
    pub engine: WriteHooks,
    /// Runs on a source after the write published, before it is renamed to its delete name.
    pub before_stage: Option<PathHook>,
    /// Runs after the rename to the delete name, before the renamed file is hashed.
    pub after_stage: Option<StageHook>,
}

impl AddSeams {
    pub fn none() -> Self {
        Self::default()
    }

    /// What the daemon runs with: no seams, unless built with `test-seams` and
    /// `LOKR_TEST_SEAM_HOOK` is set.
    pub fn for_daemon() -> Self {
        #[cfg(feature = "test-seams")]
        {
            Self::from_env()
        }
        #[cfg(not(feature = "test-seams"))]
        {
            Self::none()
        }
    }

    pub(crate) fn before_stage(&self, source: &Path) -> io::Result<()> {
        match &self.before_stage {
            Some(hook) => hook(source),
            None => Ok(()),
        }
    }

    pub(crate) fn after_stage(&self, source: &Path, staged: &Path) -> io::Result<()> {
        match &self.after_stage {
            Some(hook) => hook(source, staged),
            None => Ok(()),
        }
    }
}

/// What the daemon's checkouts run with: no seams, unless built with `test-seams` and
/// `LOKR_TEST_SEAM_HOOK` is set.
pub fn checkout_seams_for_daemon() -> CheckoutSeams {
    #[cfg(feature = "test-seams")]
    {
        checkout_seams_from_env()
    }
    #[cfg(not(feature = "test-seams"))]
    {
        CheckoutSeams::none()
    }
}

/// What the daemon's `unlock` runs before it reads the key version and checks the password: no
/// seam, unless built with `test-seams` and `LOKR_TEST_SEAM_HOOK` is set.
pub fn unlock_seam_for_daemon() -> Option<PathHook> {
    #[cfg(feature = "test-seams")]
    {
        unlock_seam_from_env()
    }
    #[cfg(not(feature = "test-seams"))]
    {
        None
    }
}

/// The clock checkouts expire by: the system clock, unless built with `test-seams` and
/// `LOKR_TEST_CLOCK` names an offset file.
pub fn clock_for_daemon() -> Arc<dyn Clock> {
    #[cfg(feature = "test-seams")]
    if let Some(path) = std::env::var_os(CLOCK_ENV) {
        log::warn!("seams: test clock {} is active", Path::new(&path).display());
        return Arc::new(crate::checkout::clock::OffsetFileClock { path: path.into() });
    }
    Arc::new(SystemClock)
}

/// The watchers' stand-in for a lost inotify queue. Production has neither file.
#[derive(Debug, Clone, Default)]
pub struct WatchSeams {
    /// While this file exists, every notify event is dropped, as an overflowed queue loses them.
    pub mute: Option<PathBuf>,
    /// When this file appears, a watcher removes it and handles a notify `Rescan` event.
    pub rescan: Option<PathBuf>,
}

impl WatchSeams {
    pub fn none() -> Self {
        Self::default()
    }

    /// What the daemon's watchers run with: no seams, unless built with `test-seams` and
    /// `LOKR_TEST_WATCH_SEAM` names a directory, which then holds the `mute` and `rescan` files.
    pub fn for_daemon() -> Self {
        #[cfg(feature = "test-seams")]
        if let Some(dir) = std::env::var_os(WATCH_SEAM_ENV) {
            let dir = PathBuf::from(dir);
            log::warn!("seams: test watch seam {} is active", dir.display());
            return Self {
                mute: Some(dir.join("mute")),
                rescan: Some(dir.join("rescan")),
            };
        }
        Self::none()
    }
}

#[cfg(feature = "test-seams")]
pub const WATCH_SEAM_ENV: &str = "LOKR_TEST_WATCH_SEAM";

#[cfg(feature = "test-seams")]
pub const SEAM_HOOK_ENV: &str = "LOKR_TEST_SEAM_HOOK";

#[cfg(feature = "test-seams")]
pub const CLOCK_ENV: &str = "LOKR_TEST_CLOCK";

/// Run the script named by `LOKR_TEST_SEAM_HOOK` as `<script> extract-entry <file>` after each
/// file a checkout extracts, as `<script> before-track <dir>` after the extract, with the
/// archive lock held, before the checkout is registered, as `<script> before-expiry-key <archive>`
/// in an expiry before the checkout's key is resolved, and as `<script> write-back <temp>` before
/// a write-back's temp archive is renamed over the archive. A non-zero exit fails the create, the
/// expiry attempt or the write-back.
#[cfg(feature = "test-seams")]
pub fn checkout_seams_from_env() -> CheckoutSeams {
    let Some(script) = std::env::var_os(SEAM_HOOK_ENV) else {
        return CheckoutSeams::none();
    };
    let run = move |point: &'static str| {
        let script = script.clone();
        move |path: &Path| -> io::Result<()> {
            let status = std::process::Command::new(&script).arg(point).arg(path).status()?;
            if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!("seam {point} exited {status}")))
            }
        }
    };
    CheckoutSeams {
        extract: lokr_core::engine::ExtractHooks {
            after_entry: Some(Box::new(run("extract-entry"))),
        },
        before_track: Some(Box::new(run("before-track"))),
        before_expiry_key: Some(Box::new(run("before-expiry-key"))),
        write: lokr_core::engine::WriteHooks {
            before_rename: Some(Box::new(run("write-back"))),
            ..lokr_core::engine::WriteHooks::none()
        },
    }
}

/// Run the script named by `LOKR_TEST_SEAM_HOOK` as `<script> before-unlock <archive>` at the
/// start of each `unlock`, before its checks. A non-zero exit fails the unlock.
#[cfg(feature = "test-seams")]
pub fn unlock_seam_from_env() -> Option<PathHook> {
    let script = std::env::var_os(SEAM_HOOK_ENV)?;
    Some(Box::new(move |archive: &Path| -> io::Result<()> {
        let status = std::process::Command::new(&script)
            .arg("before-unlock")
            .arg(archive)
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("seam before-unlock exited {status}")))
        }
    }))
}

#[cfg(feature = "test-seams")]
impl AddSeams {
    /// Run the script named by `LOKR_TEST_SEAM_HOOK` as `<script> <point> <path>...` at
    /// `before-rename`, `after-rename`, `unchanged-sync`, `before-stage` and `after-stage`. A
    /// non-zero exit is the hook's error.
    pub fn from_env() -> Self {
        let Some(script) = std::env::var_os(SEAM_HOOK_ENV) else {
            return Self::none();
        };
        log::warn!("seams: test seam script {} is active", Path::new(&script).display());
        let run = move |point: &'static str| {
            let script = script.clone();
            move |paths: &[&Path]| -> io::Result<()> {
                let status = std::process::Command::new(&script).arg(point).args(paths).status()?;
                if status.success() {
                    Ok(())
                } else {
                    Err(io::Error::other(format!("seam {point} exited {status}")))
                }
            }
        };
        let (before_rename, after_rename, unchanged_sync, before_stage, after_stage) = (
            run("before-rename"),
            run("after-rename"),
            run("unchanged-sync"),
            run("before-stage"),
            run("after-stage"),
        );
        Self {
            engine: WriteHooks {
                before_rename: Some(Box::new(move |temp| before_rename(&[temp]))),
                after_rename: Some(Box::new(move |archive| after_rename(&[archive]))),
                before_unchanged_sync: Some(Box::new(move |archive| unchanged_sync(&[archive]))),
                ..WriteHooks::none()
            },
            before_stage: Some(Box::new(move |source| before_stage(&[source]))),
            after_stage: Some(Box::new(move |source, staged| after_stage(&[source, staged]))),
        }
    }
}

impl fmt::Debug for AddSeams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AddSeams")
            .field("engine", &self.engine)
            .field("before_stage", &self.before_stage.is_some())
            .field("after_stage", &self.after_stage.is_some())
            .finish()
    }
}
