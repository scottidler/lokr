//! `add`: plan the sources (loud rejections, directory recursion), write them as one solid block
//! (dedupe and replace are the engine's), then, still under the archive lock, delete each source
//! that still hashes to what the archive holds, and remove directory arguments bottom-up once
//! empty. `PublishedUncertain` keeps every source.

mod delete;
mod plan;

use std::path::{Path, PathBuf};

use eyre::{Result, bail, eyre};
use lokr_core::engine::{self, AddAction, AddReport, ArchiveKey, EntrySource, LockDir, NewEntry, Publish};

pub use delete::{Kept, delete_verified, remove_empty_dirs};
pub use plan::{AddPlan, PlannedEntry, Rejection, plan};

use crate::seams::AddSeams;

/// What an `add` did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddOutcome {
    pub added: u32,
    pub replaced: u32,
    pub unchanged: u32,
    /// Sources archived but not deleted.
    pub kept: Vec<Kept>,
    /// Directories removed because they ended up empty.
    pub removed_dirs: Vec<PathBuf>,
}

/// Add the planned sources to `archive` (an archive identity) with `key`, locked in `locks`.
pub fn run(archive: &Path, key: &ArchiveKey, plan: AddPlan, locks: &LockDir, seams: &AddSeams) -> Result<AddOutcome> {
    log::debug!("add::run: {} entries into {}", plan.entries.len(), archive.display());
    let items = plan.entries.iter().map(new_entry).collect();
    let (report, cleanup) = engine::add_and_then(archive, key, items, locks, &seams.engine, |report| {
        delete_sources(&plan, report, seams)
    })?;
    let (kept, removed_dirs) = cleanup?;
    let mut outcome = AddOutcome {
        kept,
        removed_dirs,
        ..AddOutcome::default()
    };
    for item in &report.items {
        match item.action {
            AddAction::Added => outcome.added += 1,
            AddAction::Replaced => outcome.replaced += 1,
            AddAction::Unchanged => outcome.unchanged += 1,
        }
    }
    log::info!(
        "add::run: {} added {}, replaced {}, unchanged {}, kept {}",
        archive.display(),
        outcome.added,
        outcome.replaced,
        outcome.unchanged,
        outcome.kept.len()
    );
    Ok(outcome)
}

fn new_entry(entry: &PlannedEntry) -> NewEntry {
    match entry {
        PlannedEntry::File { path, name } => NewEntry::File {
            name: name.clone(),
            source: EntrySource::Path(path.clone()),
        },
        PlannedEntry::Dir { name, .. } => NewEntry::Dir { name: name.clone() },
    }
}

/// Runs under the archive lock once the write is done (or nothing needed writing). A write whose
/// durability is not confirmed keeps every source.
fn delete_sources(plan: &AddPlan, report: &AddReport, seams: &AddSeams) -> Result<(Vec<Kept>, Vec<PathBuf>)> {
    if let Some(Publish::PublishedUncertain { error }) = &report.publish {
        bail!(
            "archive written, durability not confirmed: {error}; kept every source ({})",
            plan.entries.len()
        );
    }
    let mut kept = Vec::new();
    let mut dirs = Vec::new();
    for (entry, item) in plan.entries.iter().zip(&report.items) {
        // The client's cwd is never removed, even when it ends up empty.
        if entry.name() != item.name {
            bail!("add report out of order: planned {}, got {}", entry.name(), item.name);
        }
        match entry {
            PlannedEntry::File { path, .. } => {
                let archived = item
                    .sha256
                    .ok_or_else(|| eyre!("no archived digest for {}; source kept", path.display()))?;
                if let Err(k) = delete_verified(path, &archived, seams) {
                    kept.push(k);
                }
            }
            PlannedEntry::Dir { path, .. } if *path != plan.cwd => dirs.push(path.clone()),
            PlannedEntry::Dir { .. } => {}
        }
    }
    Ok((kept, remove_empty_dirs(&dirs)))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::fs;
    use std::io;

    use lokr_core::engine::WriteHooks;
    use lokr_ipc::AddPath;

    use super::*;

    const PW: &str = "add-test-password";

    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let fx = Self {
                dir: tempfile::tempdir().unwrap(),
            };
            fs::create_dir_all(fx.work()).unwrap();
            fx
        }

        fn work(&self) -> PathBuf {
            self.dir.path().canonicalize().unwrap().join("work")
        }

        fn archive(&self) -> PathBuf {
            self.work().join("box.7z")
        }

        fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
            let path = self.work().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        }

        /// Run from `work/`, each path given relative to it.
        fn run(&self, paths: &[PathBuf], seams: &AddSeams) -> Result<AddOutcome> {
            self.run_in(&self.work(), paths, seams)
        }

        fn run_in(&self, cwd: &Path, paths: &[PathBuf], seams: &AddSeams) -> Result<AddOutcome> {
            let paths: Vec<AddPath> = paths
                .iter()
                .map(|p| AddPath {
                    given: match p.strip_prefix(cwd).unwrap().display().to_string() {
                        empty if empty.is_empty() => ".".to_string(),
                        given => given,
                    },
                    path: p.display().to_string(),
                })
                .collect();
            let runtime = self.dir.path().canonicalize().unwrap().join("run");
            let plan = plan(&self.archive(), &paths, &cwd.display().to_string(), &runtime)?;
            run(
                &self.archive(),
                &ArchiveKey::new(PW).unwrap(),
                plan,
                &LockDir::new(self.dir.path()),
                seams,
            )
        }

        fn digests(&self) -> std::collections::BTreeMap<String, lokr_core::digest::Sha256Digest> {
            let mut open = engine::open(&self.archive(), &ArchiveKey::new(PW).unwrap()).unwrap();
            let names = open.entries().into_iter().map(|e| e.name).collect();
            open.hash_entries(&names).unwrap().digests
        }
    }

    #[test]
    fn sources_and_empty_dirs_are_removed_after_the_write() {
        let fx = Fixture::new();
        let a = fx.write("a.txt", b"alpha");
        fx.write("docs/b.txt", b"bravo");
        fs::create_dir_all(fx.work().join("docs/empty")).unwrap();
        let outcome = fx.run(&[a.clone(), fx.work().join("docs")], &AddSeams::none()).unwrap();
        assert_eq!((outcome.added, outcome.kept.len()), (4, 0), "{outcome:?}");
        assert!(!a.exists() && !fx.work().join("docs").exists());
        assert_eq!(outcome.removed_dirs.len(), 2);
        assert_eq!(
            fx.digests().keys().cloned().collect::<Vec<_>>(),
            vec!["a.txt", "docs/b.txt"]
        );
    }

    #[test]
    fn the_cwd_is_never_removed_even_when_empty() {
        let fx = Fixture::new();
        let inner = fx.work().join("inner");
        fx.write("inner/a.txt", b"alpha");
        fs::create_dir_all(inner.join("hollow")).unwrap();
        // `.` and the cwd's absolute path are both the cwd.
        let outcome = fx
            .run_in(&inner, std::slice::from_ref(&inner), &AddSeams::none())
            .unwrap();
        assert_eq!(outcome.removed_dirs, vec![inner.join("hollow")]);
        assert!(inner.is_dir(), "the cwd was removed");
        fx.write("inner/b.txt", b"bravo");
        let absolute = AddPath {
            given: inner.display().to_string(),
            path: inner.display().to_string(),
        };
        let runtime = fx.dir.path().canonicalize().unwrap().join("run");
        let plan = plan(&fx.archive(), &[absolute], &inner.display().to_string(), &runtime).unwrap();
        let outcome = run(
            &fx.archive(),
            &ArchiveKey::new(PW).unwrap(),
            plan,
            &LockDir::new(fx.dir.path()),
            &AddSeams::none(),
        )
        .unwrap();
        assert_eq!((outcome.added, outcome.removed_dirs.len()), (2, 0), "{outcome:?}");
        assert!(inner.is_dir(), "the cwd was removed");
    }

    #[test]
    fn uncertain_publish_keeps_every_source() {
        let fx = Fixture::new();
        let a = fx.write("a.txt", b"alpha");
        let seams = AddSeams {
            engine: WriteHooks {
                after_rename: Some(Box::new(|_| Err(io::Error::other("injected dir fsync failure")))),
                ..WriteHooks::none()
            },
            ..AddSeams::none()
        };
        let err = fx.run(std::slice::from_ref(&a), &seams).unwrap_err();
        assert!(
            err.to_string().contains("archive written, durability not confirmed"),
            "{err}"
        );
        assert_eq!(fs::read(&a).unwrap(), b"alpha");
        assert!(fx.archive().exists());
    }

    #[test]
    fn failed_write_touches_no_source() {
        let fx = Fixture::new();
        let a = fx.write("a.txt", b"alpha");
        let seams = AddSeams {
            engine: WriteHooks {
                before_rename: Some(Box::new(|_| Err(io::Error::other("injected")))),
                ..WriteHooks::none()
            },
            ..AddSeams::none()
        };
        let err = fx.run(std::slice::from_ref(&a), &seams).unwrap_err();
        assert!(err.to_string().contains("not published"), "{err}");
        assert_eq!(fs::read(&a).unwrap(), b"alpha");
        assert!(!fx.archive().exists());
    }

    #[test]
    fn unchanged_source_is_deleted_too() {
        let fx = Fixture::new();
        let a = fx.write("a.txt", b"alpha");
        fx.run(std::slice::from_ref(&a), &AddSeams::none()).unwrap();
        fx.write("a.txt", b"alpha");
        let outcome = fx.run(std::slice::from_ref(&a), &AddSeams::none()).unwrap();
        assert_eq!((outcome.added, outcome.unchanged), (0, 1));
        assert!(!a.exists());
    }
}
