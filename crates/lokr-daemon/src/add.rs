//! `add`: plan the sources (loud rejections, directory recursion), write them as one solid block
//! (dedupe, keep-both and replace are the engine's), then, still under the archive lock, delete
//! each source that still hashes to what the archive holds under its stored name, and remove
//! directory arguments bottom-up once empty. `PublishedUncertain` keeps every source.

mod delete;
mod plan;

use std::path::{Path, PathBuf};

use eyre::{Result, bail, eyre};
use lokr_core::engine::{
    self, AddAction, AddReport, AddedItem, ArchiveKey, ClashRule, EntrySource, LockDir, NewEntry, Publish,
};

pub use delete::{Kept, delete_verified, remove_empty_dirs};
pub use plan::{AddPlan, PlannedEntry, Rejection, plan};

use crate::remove::json_len;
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
    /// In plan order: every entry added under its requested name, and every input stored under
    /// its keep-both name (added, or already there).
    pub named: Vec<NamedEntry>,
}

/// An entry name `add` reports back, so the user sees the names to use with `ls`, `get` and `rm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedEntry {
    /// The name the archive holds.
    pub stored: String,
    /// The name asked for, when it already held different bytes and `stored` is its keep-both
    /// name.
    pub kept_both_of: Option<String>,
}

impl NamedEntry {
    /// The entry to report for `item`, if any: an unchanged or replaced entry under its own name
    /// is not reported.
    fn of(item: &AddedItem) -> Option<Self> {
        if item.kept_both() {
            Some(Self {
                stored: item.stored.clone(),
                kept_both_of: Some(item.requested.clone()),
            })
        } else if item.action == AddAction::Added {
            Some(Self {
                stored: item.stored.clone(),
                kept_both_of: None,
            })
        } else {
            None
        }
    }
}

/// The named entries a reply lists: in order, as many as fit in `cap` bytes of encoded JSON (each
/// name, and the name it was kept both of, quoted and escaped, plus a separator), and how many
/// more there are.
pub fn listed(named: &[NamedEntry], cap: usize) -> (Vec<NamedEntry>, u64) {
    let mut out = Vec::new();
    let mut used = 0usize;
    for entry in named {
        let cost = json_len(&entry.stored) + entry.kept_both_of.as_deref().map_or(0, json_len) + 1;
        if used + cost > cap {
            break;
        }
        used += cost;
        out.push(entry.clone());
    }
    let more = u64::try_from(named.len() - out.len()).unwrap_or(u64::MAX);
    (out, more)
}

/// Add the planned sources to `archive` (an archive identity) with `key`, locked in `locks`. A
/// name the archive holds with other content is settled by `clash`.
pub fn run(
    archive: &Path,
    key: &ArchiveKey,
    plan: AddPlan,
    clash: ClashRule,
    locks: &LockDir,
    seams: &AddSeams,
) -> Result<AddOutcome> {
    log::debug!(
        "add::run: {} entries into {} ({clash:?})",
        plan.entries.len(),
        archive.display()
    );
    let items = plan.entries.iter().map(new_entry).collect();
    let (report, cleanup) = engine::add_and_then(archive, key, items, clash, locks, &seams.engine, |report| {
        delete_sources(&plan, report, seams)
    })?;
    let (kept, removed_dirs) = cleanup?;
    let mut outcome = AddOutcome {
        kept,
        removed_dirs,
        named: report.items.iter().filter_map(NamedEntry::of).collect(),
        ..AddOutcome::default()
    };
    for item in &report.items {
        match item.action {
            AddAction::Added => outcome.added += 1,
            AddAction::Replaced => outcome.replaced += 1,
            AddAction::Unchanged => outcome.unchanged += 1,
        }
    }
    for named in &outcome.named {
        if let Some(original) = &named.kept_both_of {
            log::info!(
                "add::run: {}: {original} already held different bytes; kept both, the new one as {}",
                archive.display(),
                named.stored
            );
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
        // Keyed on the requested name: a kept-both item is stored under another one.
        if entry.name() != item.requested {
            bail!(
                "add report out of order: planned {}, got {}",
                entry.name(),
                item.requested
            );
        }
        match entry {
            PlannedEntry::File { path, .. } => {
                // The digest the archive holds at the stored name, the one the source must match.
                let archived = item
                    .sha256
                    .ok_or_else(|| eyre!("no archived digest for {}; source kept", path.display()))?;
                if let Err(k) = delete_verified(path, &archived, seams) {
                    kept.push(k);
                }
            }
            // The client's cwd is never removed, even when it ends up empty.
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

        /// Run from `work/`, keeping both on a name clash.
        fn run(&self, paths: &[PathBuf], seams: &AddSeams) -> Result<AddOutcome> {
            self.run_in(&self.work(), paths, ClashRule::KeepBoth, seams)
        }

        fn run_in(&self, cwd: &Path, paths: &[PathBuf], clash: ClashRule, seams: &AddSeams) -> Result<AddOutcome> {
            let paths: Vec<AddPath> = paths
                .iter()
                .map(|p| AddPath {
                    path: p.display().to_string(),
                })
                .collect();
            let runtime = self.dir.path().canonicalize().unwrap().join("run");
            let plan = plan(&self.archive(), &paths, &cwd.display().to_string(), &runtime)?;
            run(
                &self.archive(),
                &ArchiveKey::new(PW).unwrap(),
                plan,
                clash,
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
        let outcome = fx
            .run_in(
                &inner,
                std::slice::from_ref(&inner),
                ClashRule::KeepBoth,
                &AddSeams::none(),
            )
            .unwrap();
        assert_eq!(outcome.removed_dirs, vec![inner.join("hollow")]);
        assert!(inner.is_dir(), "the cwd was removed");
        // The cwd spelled through a `..` is the same canonical dir.
        fx.write("inner/b.txt", b"bravo");
        let dotted = inner.join("hollow-gone").join("..");
        fs::create_dir_all(inner.join("hollow-gone")).unwrap();
        let outcome = fx
            .run_in(&inner, &[dotted], ClashRule::KeepBoth, &AddSeams::none())
            .unwrap();
        assert_eq!(
            (outcome.added, outcome.unchanged, outcome.removed_dirs.len()),
            (2, 1, 1),
            "{outcome:?}"
        );
        assert!(inner.is_dir(), "the cwd was removed");
        assert!(fx.digests().contains_key("inner/b.txt"));
    }

    /// D1 plumbing: the second `a.txt` is stored under its keep-both name, and its source is
    /// still matched (by requested name) and deleted (against the stored name's digest).
    #[test]
    fn a_kept_both_source_is_deleted_against_its_stored_digest() {
        let fx = Fixture::new();
        let a = fx.write("one/a.txt", b"first");
        fx.run(std::slice::from_ref(&a), &AddSeams::none()).unwrap();
        let b = fx.write("two/a.txt", b"second");
        let outcome = fx.run(std::slice::from_ref(&b), &AddSeams::none()).unwrap();
        let kept_as = lokr_core::collision::conflict_name(
            "a.txt",
            &lokr_core::digest::Sha256Digest::of(b"second"),
            lokr_core::collision::SuffixForm::Short,
        );
        assert_eq!(
            outcome.named,
            vec![NamedEntry {
                stored: kept_as.clone(),
                kept_both_of: Some("a.txt".to_string()),
            }]
        );
        assert_eq!((outcome.added, outcome.replaced, outcome.kept.len()), (1, 0, 0));
        assert!(!b.exists(), "the kept-both source is deleted");
        let digests = fx.digests();
        assert_eq!(digests["a.txt"], lokr_core::digest::Sha256Digest::of(b"first"));
        assert_eq!(digests[&kept_as], lokr_core::digest::Sha256Digest::of(b"second"));

        // The same bytes again dedupe onto the keep-both name: unchanged, still named, deleted.
        let c = fx.write("three/a.txt", b"second");
        let outcome = fx.run(std::slice::from_ref(&c), &AddSeams::none()).unwrap();
        assert_eq!((outcome.added, outcome.unchanged), (0, 1));
        assert_eq!(outcome.named[0].stored, kept_as);
        assert!(!c.exists());
    }

    #[test]
    fn replace_rule_replaces_and_names_nothing() {
        let fx = Fixture::new();
        let a = fx.write("one/a.txt", b"first");
        fx.run(std::slice::from_ref(&a), &AddSeams::none()).unwrap();
        let b = fx.write("two/a.txt", b"second");
        let outcome = fx
            .run_in(
                &fx.work(),
                std::slice::from_ref(&b),
                ClashRule::Replace,
                &AddSeams::none(),
            )
            .unwrap();
        assert_eq!((outcome.added, outcome.replaced), (0, 1));
        assert!(outcome.named.is_empty(), "{outcome:?}");
        assert!(!b.exists());
        assert_eq!(
            fx.digests().into_iter().collect::<Vec<_>>(),
            vec![("a.txt".to_string(), lokr_core::digest::Sha256Digest::of(b"second"))]
        );
    }

    #[test]
    fn listed_caps_by_encoded_bytes_and_counts_the_rest() {
        let named: Vec<NamedEntry> = (0..10)
            .map(|i| NamedEntry {
                stored: format!("{i:08}"),
                kept_both_of: None,
            })
            .collect();
        // Each costs 10 bytes of JSON plus a separator.
        let (out, more) = listed(&named, 33);
        assert_eq!((out.len(), more), (3, 7));
        let (out, more) = listed(&named, 1000);
        assert_eq!((out.len(), more), (10, 0));
        let kept = [NamedEntry {
            stored: "a".to_string(),
            kept_both_of: Some("b".to_string()),
        }];
        assert_eq!(listed(&kept, 6).1, 1, "the original name counts too");
        assert_eq!(listed(&kept, 7).1, 0);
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
