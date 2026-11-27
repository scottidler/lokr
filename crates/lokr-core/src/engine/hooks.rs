//! Failure-injection seams for the atomic write. Production passes [`WriteHooks::none`]; tests
//! use them to fail a write at a chosen step and prove what survives.

use std::fmt;
use std::io;
use std::path::Path;

pub type PathHook = Box<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;
pub type NameHook = Box<dyn Fn(&str) -> String + Send + Sync>;

#[derive(Default)]
pub struct WriteHooks {
    /// Runs on the temp archive after it is written and fsynced, before the inventory gate. It
    /// may rewrite the temp file to prove the gate catches it; an error fails the write.
    pub after_temp_written: Option<PathHook>,
    /// Runs on the temp archive after the inventory gate, before the rename. An error is a
    /// failure before the rename: `NotPublished`.
    pub before_rename: Option<PathHook>,
    /// Runs on the published archive after the rename, before the directory fsync. An error is a
    /// failure after the rename: `PublishedUncertain`.
    pub after_rename: Option<PathHook>,
    /// Runs on the archive before the fsync of a write that found nothing to write (every input
    /// already held). An error is a failed fsync: `PublishedUncertain`.
    pub before_unchanged_sync: Option<PathHook>,
    /// Maps a raw-copied entry's name to the name written for it. The production mapping is the
    /// identity; a test swaps names to prove the gate checks name-to-content binding.
    pub raw_entry_name: Option<NameHook>,
}

impl WriteHooks {
    pub fn none() -> Self {
        Self::default()
    }

    pub(crate) fn run(hook: &Option<PathHook>, path: &Path) -> io::Result<()> {
        match hook {
            Some(hook) => hook(path),
            None => Ok(()),
        }
    }

    pub(crate) fn raw_name(&self, name: &str) -> String {
        match &self.raw_entry_name {
            Some(hook) => hook(name),
            None => name.to_string(),
        }
    }
}

impl fmt::Debug for WriteHooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WriteHooks")
            .field("after_temp_written", &self.after_temp_written.is_some())
            .field("before_rename", &self.before_rename.is_some())
            .field("after_rename", &self.after_rename.is_some())
            .field("before_unchanged_sync", &self.before_unchanged_sync.is_some())
            .field("raw_entry_name", &self.raw_entry_name.is_some())
            .finish()
    }
}

/// Failure-injection seam for [`super::extract`]. Production passes [`ExtractHooks::none`].
#[derive(Default)]
pub struct ExtractHooks {
    /// Runs on each file after it is written to the destination. An error fails the extract, as a
    /// full tmpfs (`ENOSPC`) would.
    pub after_entry: Option<PathHook>,
}

impl ExtractHooks {
    pub fn none() -> Self {
        Self::default()
    }
}

impl fmt::Debug for ExtractHooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtractHooks")
            .field("after_entry", &self.after_entry.is_some())
            .finish()
    }
}
