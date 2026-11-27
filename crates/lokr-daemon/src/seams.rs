//! Failure-injection seams for `add` (the engine's write hooks plus two points in the source
//! delete) and `checkout` (a point after each extracted file), and the clock checkouts expire by.
//! Production passes [`AddSeams::none`], [`CheckoutSeams::none`] and the system clock. The
//! `test-seams` cargo feature, enabled only by the `lokr` package's dev-dependency, compiles in
//! the env readers: the end-to-end tests point `LOKR_TEST_SEAM_HOOK` at a script the daemon runs
//! at each point, and `LOKR_TEST_CLOCK` at a file holding a clock offset in seconds. A release
//! build has no code that reads either.

use std::fmt;
use std::io;
use std::path::Path;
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

#[cfg(feature = "test-seams")]
pub const SEAM_HOOK_ENV: &str = "LOKR_TEST_SEAM_HOOK";

#[cfg(feature = "test-seams")]
pub const CLOCK_ENV: &str = "LOKR_TEST_CLOCK";

/// Run the script named by `LOKR_TEST_SEAM_HOOK` as `<script> extract-entry <file>` after each
/// file a checkout extracts. A non-zero exit fails the extract.
#[cfg(feature = "test-seams")]
pub fn checkout_seams_from_env() -> CheckoutSeams {
    let Some(script) = std::env::var_os(SEAM_HOOK_ENV) else {
        return CheckoutSeams::none();
    };
    CheckoutSeams {
        extract: lokr_core::engine::ExtractHooks {
            after_entry: Some(Box::new(move |file| {
                let status = std::process::Command::new(&script)
                    .arg("extract-entry")
                    .arg(file)
                    .status()?;
                if status.success() {
                    Ok(())
                } else {
                    Err(io::Error::other(format!("seam extract-entry exited {status}")))
                }
            })),
        },
    }
}

#[cfg(feature = "test-seams")]
impl AddSeams {
    /// Run the script named by `LOKR_TEST_SEAM_HOOK` as `<script> <point> <path>...` at
    /// `before-rename`, `after-rename`, `before-stage` and `after-stage`. A non-zero exit is the
    /// hook's error.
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
        let (before_rename, after_rename, before_stage, after_stage) = (
            run("before-rename"),
            run("after-rename"),
            run("before-stage"),
            run("after-stage"),
        );
        Self {
            engine: WriteHooks {
                before_rename: Some(Box::new(move |temp| before_rename(&[temp]))),
                after_rename: Some(Box::new(move |archive| after_rename(&[archive]))),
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
