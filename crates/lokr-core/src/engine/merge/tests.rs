#![allow(clippy::unwrap_used)]
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use sevenz_rust2::encoder_options::AesEncoderOptions;
use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, NtTime, SourceReader};

use super::*;
use crate::collision::CollisionError;
use crate::engine::{ClashRule, LockDir, PathHook, add, open};
use crate::names;

const SRC_PW: &str = "merge-source-password";
const DST_PW: &str = "merge-destination-password";

fn src_key() -> ArchiveKey {
    ArchiveKey::new(SRC_PW).unwrap()
}

fn dst_key() -> ArchiveKey {
    ArchiveKey::new(DST_PW).unwrap()
}

fn no_guard() -> Result<(), EngineError> {
    Ok(())
}

fn sha(bytes: &[u8]) -> Sha256Digest {
    Sha256Digest::of(bytes)
}

fn file(name: &str, bytes: &[u8]) -> NewEntry {
    NewEntry::File {
        name: name.to_string(),
        source: EntrySource::Bytes(bytes.to_vec()),
    }
}

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir(fixture.staging()).unwrap();
        fs::create_dir(fixture.root().join("locks")).unwrap();
        fixture
    }

    fn locks(&self) -> LockDir {
        LockDir::new(self.root().join("locks"))
    }

    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn staging(&self) -> PathBuf {
        self.root().join("staging")
    }

    fn src(&self) -> PathBuf {
        self.root().join("src.7z")
    }

    fn dst(&self) -> PathBuf {
        self.root().join("dst.7z")
    }

    fn make(&self, path: &Path, key: &ArchiveKey, entries: Vec<NewEntry>) {
        add(
            path,
            key,
            entries,
            ClashRule::Replace,
            &self.locks(),
            &WriteHooks::none(),
        )
        .unwrap();
    }

    fn merge(&self) -> Result<MergeReport, EngineError> {
        self.merge_with(&WriteHooks::none())
    }

    fn merge_with(&self, hooks: &WriteHooks) -> Result<MergeReport, EngineError> {
        merge(
            &self.src(),
            Some(&src_key()),
            &self.dst(),
            &dst_key(),
            &self.staging(),
            &self.locks(),
            hooks,
            no_guard,
        )
    }

    /// The names in the archives' dir, the staging and lock dirs aside: a leftover delete name
    /// shows here.
    fn archive_names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.root())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != "staging" && name != "locks")
            .collect();
        names.sort();
        names
    }

    fn staging_is_empty(&self) -> bool {
        fs::read_dir(self.staging()).unwrap().next().is_none()
    }
}

/// Every file entry of `archive` with its content digest.
fn contents(archive: &Path, key: &ArchiveKey) -> BTreeMap<String, Sha256Digest> {
    let mut open = open(archive, key).unwrap();
    let names = open.entries().into_iter().map(|e| e.name).collect();
    open.hash_entries(&names).unwrap().digests
}

fn expected(pairs: &[(&str, &[u8])]) -> BTreeMap<String, Sha256Digest> {
    pairs.iter().map(|(n, b)| (n.to_string(), sha(b))).collect()
}

fn actions(report: &MergeReport) -> Vec<(String, MergeAction)> {
    report
        .items
        .iter()
        .map(|item| (item.name.clone(), item.action.clone()))
        .collect()
}

/// A sevenz archive outside lokr's settings: `aes` is `(password, num_cycles_power)`.
fn foreign(path: &Path, aes: Option<(&str, u8)>, encrypt_header: bool, files: &[(&str, &[u8])]) {
    foreign_with_anti(path, aes, encrypt_header, files, &[]);
}

/// [`foreign`], plus a 7z anti-item (a delete marker) for each of `anti`.
fn foreign_with_anti(
    path: &Path,
    aes: Option<(&str, u8)>,
    encrypt_header: bool,
    files: &[(&str, &[u8])],
    anti: &[&str],
) {
    let mut writer = ArchiveWriter::create(path).unwrap();
    let mut methods = Vec::new();
    if let Some((password, power)) = aes {
        let mut options = AesEncoderOptions::new(Password::from(password));
        options.num_cycles_power = power;
        methods.push(EncoderConfiguration::from(options));
    }
    methods.push(EncoderConfiguration::new(EncoderMethod::LZMA2));
    writer.set_content_methods(methods);
    writer.set_encrypt_header(encrypt_header);
    let entries = files.iter().map(|(name, _)| ArchiveEntry::new_file(name)).collect();
    let readers = files.iter().map(|(_, bytes)| SourceReader::new(*bytes)).collect();
    writer.push_archive_entries(entries, readers).unwrap();
    for name in anti {
        let mut marker = ArchiveEntry::new_file(name);
        marker.is_anti_item = true;
        writer.push_archive_entry::<&[u8]>(marker, None).unwrap();
    }
    writer.finish().unwrap();
}

#[test]
fn merge_adds_new_dedupes_identical_and_renames_conflicts() {
    let fx = Fixture::new();
    fx.make(
        &fx.dst(),
        &dst_key(),
        vec![file("same.txt", b"same"), file("b.txt", b"dst bravo")],
    );
    fx.make(
        &fx.src(),
        &src_key(),
        vec![
            file("same.txt", b"same"),
            file("b.txt", b"src bravo"),
            file("new/c.txt", b"charlie"),
            file("empty.dat", b""),
            NewEntry::Dir { name: "hollow".into() },
        ],
    );
    let report = fx.merge().unwrap();

    let renamed = conflict_name("b.txt", &sha(b"src bravo"), SuffixForm::Short);
    let mut got = actions(&report);
    got.sort_by(|a, b| a.0.cmp(&b.0));
    let mut want = vec![
        (
            "b.txt".to_string(),
            MergeAction::Renamed {
                saved_as: renamed.clone(),
            },
        ),
        ("empty.dat".to_string(), MergeAction::Added),
        ("hollow".to_string(), MergeAction::Added),
        ("new/c.txt".to_string(), MergeAction::Added),
        (
            "same.txt".to_string(),
            MergeAction::Deduped {
                name: "same.txt".into(),
            },
        ),
    ];
    want.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(got, want);
    assert!(report.publish.as_ref().is_some_and(Publish::is_published));
    assert_eq!(
        contents(&fx.dst(), &dst_key()),
        expected(&[
            ("b.txt", b"dst bravo"),
            (&renamed, b"src bravo"),
            ("empty.dat", b""),
            ("new/c.txt", b"charlie"),
            ("same.txt", b"same"),
        ])
    );
    let dst_entries = open(&fx.dst(), &dst_key()).unwrap().entries();
    assert!(
        dst_entries
            .iter()
            .any(|e| e.name == "hollow" && e.kind == EntryKind::Dir)
    );
    assert_eq!(report.src, SrcOutcome::Deleted);
    assert!(!fx.src().exists(), "SRC is deleted once DST holds every entry");
    assert!(fx.staging_is_empty(), "the staging dir is removed");
}

#[test]
fn second_collision_takes_the_full_hash_and_a_taken_full_name_fails_before_writing() {
    let fx = Fixture::new();
    let incoming = sha(b"incoming");
    let short = conflict_name("a.txt", &incoming, SuffixForm::Short);
    let full = conflict_name("a.txt", &incoming, SuffixForm::Full);
    fx.make(
        &fx.dst(),
        &dst_key(),
        vec![file("a.txt", b"dst a"), file(&short, b"occupant")],
    );
    fx.make(&fx.src(), &src_key(), vec![file("a.txt", b"incoming")]);

    let report = fx.merge().unwrap();
    assert_eq!(
        actions(&report),
        vec![("a.txt".to_string(), MergeAction::Renamed { saved_as: full.clone() })]
    );
    assert_eq!(contents(&fx.dst(), &dst_key())[&full], incoming);

    // The full-hash name taken by other content: an error, and DST is not rewritten.
    let fx = Fixture::new();
    fx.make(
        &fx.dst(),
        &dst_key(),
        vec![
            file("a.txt", b"dst a"),
            file(&short, b"occupant"),
            file(&full, b"another occupant"),
        ],
    );
    fx.make(&fx.src(), &src_key(), vec![file("a.txt", b"incoming")]);
    let before = fs::read(fx.dst()).unwrap();
    let err = fx.merge().unwrap_err();
    assert!(
        matches!(err, EngineError::Collision(CollisionError::FullHashNameTaken { .. })),
        "{err}"
    );
    assert_eq!(fs::read(fx.dst()).unwrap(), before);
    assert!(fx.staging_is_empty());
}

#[test]
fn remerge_dedupes_everything_and_writes_nothing() {
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"dst a")]);
    fx.make(
        &fx.src(),
        &src_key(),
        vec![
            file("a.txt", b"src a"),
            file("b.txt", b"bravo"),
            NewEntry::Dir { name: "d".into() },
        ],
    );
    fx.merge().unwrap();
    let after_first = fs::read(fx.dst()).unwrap();

    // The first merge consumed SRC: a fresh SRC holds only what DST now has, the renamed entry
    // under its own name, so it dedupes at the keep-both name.
    fx.make(
        &fx.src(),
        &src_key(),
        vec![
            file("a.txt", b"src a"),
            file("b.txt", b"bravo"),
            NewEntry::Dir { name: "d".into() },
        ],
    );
    let report = fx.merge().unwrap();
    assert!(report.publish.is_none());
    assert!(
        report
            .items
            .iter()
            .all(|item| matches!(item.action, MergeAction::Deduped { .. })),
        "{:?}",
        report.items
    );
    assert_eq!(fs::read(fx.dst()).unwrap(), after_first, "DST not rewritten");
}

#[test]
fn new_names_hash_no_dst_block_and_copy_every_dst_block_raw() {
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
    fx.make(&fx.dst(), &dst_key(), vec![file("b.txt", b"bravo")]);
    fx.make(
        &fx.src(),
        &src_key(),
        vec![file("c.txt", b"charlie"), file("d.txt", b"delta")],
    );

    let report = fx.merge().unwrap();
    assert_eq!(report.dst_blocks_hashed, 0, "no DST block decoded for new names");
    assert_eq!(report.raw_copied_blocks, 2);
    assert_eq!(report.src_blocks_decoded, 1);
    assert_eq!(
        contents(&fx.dst(), &dst_key()),
        expected(&[
            ("a.txt", b"alpha"),
            ("b.txt", b"bravo"),
            ("c.txt", b"charlie"),
            ("d.txt", b"delta")
        ])
    );
    let blocks: BTreeSet<usize> = open(&fx.dst(), &dst_key())
        .unwrap()
        .entries()
        .iter()
        .filter_map(|e| e.block)
        .collect();
    assert_eq!(blocks.len(), 3, "the SRC entries are one new block");
}

#[test]
fn src_needing_no_password_or_with_a_plaintext_header_merges() {
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
    foreign(&fx.src(), None, false, &[("plain.txt", b"plain")]);
    let report = merge(
        &fx.src(),
        None,
        &fx.dst(),
        &dst_key(),
        &fx.staging(),
        &fx.locks(),
        &WriteHooks::none(),
        no_guard,
    )
    .unwrap();
    assert_eq!(actions(&report), vec![("plain.txt".to_string(), MergeAction::Added)]);

    let blocks = fx.root().join("blocks.7z");
    foreign(&blocks, Some((SRC_PW, 19)), false, &[("aes.txt", b"aes")]);
    merge(
        &blocks,
        Some(&src_key()),
        &fx.dst(),
        &dst_key(),
        &fx.staging(),
        &fx.locks(),
        &WriteHooks::none(),
        no_guard,
    )
    .unwrap();
    assert_eq!(
        contents(&fx.dst(), &dst_key()),
        expected(&[("a.txt", b"alpha"), ("aes.txt", b"aes"), ("plain.txt", b"plain")])
    );
    // DST stays lokr's: header encrypted, every block AES-19, DST's key only.
    assert!(open_accepted(&fx.dst(), &dst_key()).is_ok());
}

#[test]
fn wrong_src_key_is_typed_and_writes_nothing() {
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
    fx.make(&fx.src(), &src_key(), vec![file("b.txt", b"bravo")]);
    let before = fs::read(fx.dst()).unwrap();
    let err = merge(
        &fx.src(),
        Some(&dst_key()),
        &fx.dst(),
        &dst_key(),
        &fx.staging(),
        &fx.locks(),
        &WriteHooks::none(),
        no_guard,
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::WrongPassword { .. }), "{err}");
    assert_eq!(fs::read(fx.dst()).unwrap(), before);
}

#[test]
fn same_archive_is_refused_by_identity_and_by_inode() {
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
    let before = fs::read(fx.dst()).unwrap();
    let spelled = fx.root().join("staging/../dst.7z");
    let err = merge(
        &spelled,
        Some(&dst_key()),
        &fx.dst(),
        &dst_key(),
        &fx.staging(),
        &fx.locks(),
        &WriteHooks::none(),
        no_guard,
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::SameArchive { .. }), "{err}");

    let link = fx.root().join("hardlink.7z");
    fs::hard_link(fx.dst(), &link).unwrap();
    let err = merge(
        &link,
        Some(&dst_key()),
        &fx.dst(),
        &dst_key(),
        &fx.staging(),
        &fx.locks(),
        &WriteHooks::none(),
        no_guard,
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::SameArchive { .. }), "{err}");
    assert_eq!(fs::read(fx.dst()).unwrap(), before);
    assert!(fx.staging_is_empty());
}

#[test]
fn weak_or_plaintext_dst_is_refused_before_anything_is_staged() {
    let fx = Fixture::new();
    fx.make(&fx.src(), &src_key(), vec![file("b.txt", b"bravo")]);
    for (name, aes, header) in [
        ("weak.7z", Some((DST_PW, 8)), true),
        ("open.7z", Some((DST_PW, 19)), false),
    ] {
        let dst = fx.root().join(name);
        foreign(&dst, aes, header, &[("a.txt", b"alpha")]);
        let before = fs::read(&dst).unwrap();
        let err = merge(
            &fx.src(),
            Some(&src_key()),
            &dst,
            &dst_key(),
            &fx.staging(),
            &fx.locks(),
            &WriteHooks::none(),
            no_guard,
        )
        .unwrap_err();
        assert!(matches!(err, EngineError::Policy { .. }), "{name}: {err}");
        assert_eq!(fs::read(&dst).unwrap(), before, "{name} untouched");
        assert!(fx.staging_is_empty());
    }
}

#[test]
fn failed_write_removes_the_staging_dir_and_leaves_dst() {
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
    fx.make(&fx.src(), &src_key(), vec![file("b.txt", b"bravo")]);
    let before = fs::read(fx.dst()).unwrap();
    let staging = fx.staging();
    let hooks = WriteHooks {
        before_rename: Some(Box::new(move |_| {
            // Mid-write, the plaintext is staged under the staging root and nowhere else.
            let dirs: Vec<_> = fs::read_dir(&staging).unwrap().collect();
            assert_eq!(dirs.len(), 1);
            Err(io::Error::other("injected"))
        })),
        ..WriteHooks::default()
    };
    let err = merge(
        &fx.src(),
        Some(&src_key()),
        &fx.dst(),
        &dst_key(),
        &fx.staging(),
        &fx.locks(),
        &hooks,
        no_guard,
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::NotPublished { .. }), "{err}");
    assert_eq!(fs::read(fx.dst()).unwrap(), before);
    assert!(fx.staging_is_empty());
}

#[test]
fn merged_entry_keeps_the_source_entry_times() {
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
    let source = fx.root().join("old.txt");
    fs::write(&source, b"old").unwrap();
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fx.make(
        &fx.src(),
        &src_key(),
        vec![NewEntry::File {
            name: "old.txt".into(),
            source: EntrySource::Path(source),
        }],
    );
    fx.merge().unwrap();
    let dst = open(&fx.dst(), &dst_key()).unwrap();
    let entry = dst.archive().files.iter().find(|e| e.name() == "old.txt").unwrap();
    assert!(entry.has_last_modified_date);
    assert_eq!(entry.last_modified_date, NtTime::try_from(modified).unwrap());
}

#[test]
fn src_dir_over_a_dst_file_is_an_error_before_writing() {
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("d", b"a file named d")]);
    fx.make(&fx.src(), &src_key(), vec![NewEntry::Dir { name: "d".into() }]);
    let before = fs::read(fx.dst()).unwrap();
    let err = fx.merge().unwrap_err();
    assert!(
        matches!(
            err,
            EngineError::InvalidSpec {
                problem: SpecProblem::DirOverFile(_),
                ..
            }
        ),
        "{err}"
    );
    assert_eq!(fs::read(fx.dst()).unwrap(), before);
}

#[test]
fn src_entry_under_a_dst_file_is_an_error_before_writing() {
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a", b"a file named a")]);
    // SRC holds only `a/b`: no explicit `a` directory record, so `a` is an implicit parent.
    fx.make(&fx.src(), &src_key(), vec![file("a/b", b"under a")]);
    let before = fs::read(fx.dst()).unwrap();
    let err = fx.merge().unwrap_err();
    assert!(
        matches!(
            &err,
            EngineError::InvalidSpec {
                problem: SpecProblem::FileIsParent { file, entry },
                ..
            } if file == "a" && entry == "a/b"
        ),
        "{err}"
    );
    assert_eq!(fs::read(fx.dst()).unwrap(), before);
}

#[test]
fn src_entry_with_a_dotdot_name_is_refused_before_staging() {
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
    foreign(&fx.src(), None, false, &[("../escape.txt", b"evil")]);
    let err = merge(
        &fx.src(),
        None,
        &fx.dst(),
        &dst_key(),
        &fx.staging(),
        &fx.locks(),
        &WriteHooks::none(),
        no_guard,
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::EntryName(_)), "{err}");
    assert!(fx.staging_is_empty());
}

/// What a merge must leave when it does not delete SRC: SRC byte-identical at its own path, and no
/// delete name beside it.
fn assert_src_in_place(fx: &Fixture, src_before: &[u8]) {
    assert_eq!(fs::read(fx.src()).unwrap(), src_before, "SRC left as it was");
    assert_eq!(
        fx.archive_names(),
        vec!["dst.7z", "src.7z"],
        "no delete name left behind"
    );
}

#[test]
fn src_is_deleted_after_a_written_merge() {
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
    fx.make(&fx.src(), &src_key(), vec![file("b.txt", b"bravo")]);
    let report = fx.merge().unwrap();
    assert!(report.publish.as_ref().is_some_and(Publish::is_published));
    assert_eq!(report.src, SrcOutcome::Deleted);
    assert_eq!(fx.archive_names(), vec!["dst.7z"], "SRC and its delete name are gone");
    assert_eq!(
        contents(&fx.dst(), &dst_key()),
        expected(&[("a.txt", b"alpha"), ("b.txt", b"bravo")])
    );
}

#[test]
fn src_is_deleted_after_a_noop_merge() {
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
    fx.make(&fx.src(), &src_key(), vec![file("a.txt", b"alpha")]);
    let dst_before = fs::read(fx.dst()).unwrap();
    let report = fx.merge().unwrap();
    assert!(report.publish.is_none(), "nothing written");
    assert_eq!(report.src, SrcOutcome::Deleted);
    assert_eq!(fs::read(fx.dst()).unwrap(), dst_before, "DST byte-identical");
    assert_eq!(fx.archive_names(), vec!["dst.7z"]);
}

#[test]
fn src_is_kept_when_dst_durability_is_uncertain() {
    // Written: the dir fsync after the rename fails. No-op: the fsync of the unchanged DST fails.
    for (case, src_entry, hooks) in [
        (
            "written",
            file("b.txt", b"bravo"),
            WriteHooks {
                after_rename: Some(Box::new(|_| Err(io::Error::other("injected dir fsync")))),
                ..WriteHooks::default()
            },
        ),
        (
            "no-op",
            file("a.txt", b"alpha"),
            WriteHooks {
                before_unchanged_sync: Some(Box::new(|_| Err(io::Error::other("injected fsync")))),
                ..WriteHooks::default()
            },
        ),
    ] {
        let fx = Fixture::new();
        fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
        fx.make(&fx.src(), &src_key(), vec![src_entry]);
        let src_before = fs::read(fx.src()).unwrap();
        let report = fx.merge_with(&hooks).unwrap();
        assert!(
            matches!(report.publish, Some(Publish::PublishedUncertain { .. })),
            "{case}: {:?}",
            report.publish
        );
        assert_eq!(report.src, SrcOutcome::Untouched, "{case}");
        assert_src_in_place(&fx, &src_before);
    }
}

#[test]
fn src_is_untouched_when_not_published() {
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
    fx.make(&fx.src(), &src_key(), vec![file("b.txt", b"bravo")]);
    let (src_before, dst_before) = (fs::read(fx.src()).unwrap(), fs::read(fx.dst()).unwrap());
    let hooks = WriteHooks {
        before_rename: Some(Box::new(|_| Err(io::Error::other("injected")))),
        ..WriteHooks::default()
    };
    let err = fx.merge_with(&hooks).unwrap_err();
    assert!(matches!(err, EngineError::NotPublished { .. }), "{err}");
    assert_eq!(fs::read(fx.dst()).unwrap(), dst_before);
    assert_src_in_place(&fx, &src_before);
}

/// A guard's own error type, so the test proves the refusal comes back as is.
#[derive(Debug)]
enum GuardError {
    Refused,
    Engine(EngineError),
}

impl From<EngineError> for GuardError {
    fn from(e: EngineError) -> Self {
        Self::Engine(e)
    }
}

#[test]
fn src_is_untouched_on_guard_refusal() {
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
    fx.make(&fx.src(), &src_key(), vec![file("b.txt", b"bravo")]);
    let (src_before, dst_before) = (fs::read(fx.src()).unwrap(), fs::read(fx.dst()).unwrap());
    let locks = fx.locks();
    let (src, dst) = (fx.src(), fx.dst());
    let guard = || -> Result<(), GuardError> {
        // The guard runs under both archive locks.
        for archive in [&src, &dst] {
            let file = File::options().write(true).open(locks.lock_path(archive)).unwrap();
            assert!(
                fd_lock::RwLock::new(file).try_write().is_err(),
                "{} is not locked while the guard runs",
                archive.display()
            );
        }
        Err(GuardError::Refused)
    };
    let err = merge(
        &fx.src(),
        Some(&src_key()),
        &fx.dst(),
        &dst_key(),
        &fx.staging(),
        &fx.locks(),
        &WriteHooks::none(),
        guard,
    )
    .unwrap_err();
    match err {
        GuardError::Refused => {}
        GuardError::Engine(e) => panic!("expected the guard's refusal, got {e}"),
    }
    assert_eq!(fs::read(fx.dst()).unwrap(), dst_before);
    assert_src_in_place(&fx, &src_before);
    assert!(fx.staging_is_empty(), "nothing staged");
}

#[test]
fn noop_merge_with_changed_dst_keeps_src() {
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
    fx.make(&fx.src(), &src_key(), vec![file("a.txt", b"alpha")]);
    let src_before = fs::read(fx.src()).unwrap();
    // Another writer changes DST after it was opened: the no-op's stamp check must catch it.
    let hooks = WriteHooks {
        before_unchanged_sync: Some(Box::new(|dst| {
            fs::OpenOptions::new()
                .append(true)
                .open(dst)
                .and_then(|mut f| io::Write::write_all(&mut f, b"!"))
        })),
        ..WriteHooks::default()
    };
    let err = fx.merge_with(&hooks).unwrap_err();
    assert!(matches!(err, EngineError::ArchiveChanged { .. }), "{err}");
    assert_src_in_place(&fx, &src_before);
}

#[test]
fn src_changed_before_delete_is_kept() {
    // An append changes size, mtime and ctime; a chmod changes ctime alone.
    let append: PathHook = Box::new(|src| {
        fs::OpenOptions::new()
            .append(true)
            .open(src)
            .and_then(|mut f| io::Write::write_all(&mut f, b"!"))
    });
    let chmod: PathHook = Box::new(|src| {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(src)?.permissions().mode();
        fs::set_permissions(src, fs::Permissions::from_mode(mode ^ 0o040))
    });
    for (case, hook) in [("append", append), ("chmod", chmod)] {
        let fx = Fixture::new();
        fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
        fx.make(&fx.src(), &src_key(), vec![file("b.txt", b"bravo")]);
        let hooks = WriteHooks {
            before_src_delete: Some(hook),
            ..WriteHooks::default()
        };
        let report = fx.merge_with(&hooks).unwrap();
        assert!(report.publish.as_ref().is_some_and(Publish::is_published), "{case}");
        assert_eq!(
            report.src,
            SrcOutcome::Kept {
                left_at: fx.src(),
                reason: delete::SRC_CHANGED.to_string(),
            },
            "{case}"
        );
        assert_eq!(fx.archive_names(), vec!["dst.7z", "src.7z"], "{case}");
        assert_eq!(
            contents(&fx.dst(), &dst_key()),
            expected(&[("a.txt", b"alpha"), ("b.txt", b"bravo")]),
            "{case}: DST published"
        );
    }
}

#[test]
fn restore_with_src_name_taken_reports_staged_path() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.7z");
    let staged = names::delete_staging_path(&src);
    let merged = dir.path().join("merged");
    fs::write(&merged, b"the inode merged").unwrap();
    let before = delete::SrcStamp::of(&fs::symlink_metadata(&merged).unwrap());

    // The staged name holds another inode, and SRC's name was taken again: both stay.
    fs::write(&staged, b"swapped in").unwrap();
    fs::write(&src, b"a new SRC").unwrap();
    assert_eq!(
        delete::unlink_staged(&src, &staged, &before),
        SrcOutcome::Kept {
            left_at: staged.clone(),
            reason: delete::SRC_NAME_TAKEN.to_string(),
        }
    );
    assert_eq!(fs::read(&staged).unwrap(), b"swapped in");
    assert_eq!(fs::read(&src).unwrap(), b"a new SRC");

    // SRC's name free: the stranger goes back under it.
    fs::remove_file(&src).unwrap();
    assert_eq!(
        delete::unlink_staged(&src, &staged, &before),
        SrcOutcome::Kept {
            left_at: src.clone(),
            reason: delete::SRC_CHANGED.to_string(),
        }
    );
    assert_eq!(fs::read(&src).unwrap(), b"swapped in");
    assert!(!staged.exists());

    // The staged name holds the inode merged: unlinked.
    fs::rename(&merged, &staged).unwrap();
    assert_eq!(delete::unlink_staged(&src, &staged, &before), SrcOutcome::Deleted);
    assert!(!staged.exists());
}

#[test]
fn anti_item_in_src_or_dst_is_refused() {
    // SRC: a plaintext archive with a delete marker.
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
    foreign_with_anti(&fx.src(), None, false, &[("b.txt", b"bravo")], &["gone.txt"]);
    let (src_before, dst_before) = (fs::read(fx.src()).unwrap(), fs::read(fx.dst()).unwrap());
    let err = merge(
        &fx.src(),
        None,
        &fx.dst(),
        &dst_key(),
        &fx.staging(),
        &fx.locks(),
        &WriteHooks::none(),
        no_guard,
    )
    .unwrap_err();
    assert!(
        matches!(
            &err,
            EngineError::Unmergeable { archive, entry, why: Unmergeable::DeleteMarker }
                if *archive == fx.src() && entry == "gone.txt"
        ),
        "{err}"
    );
    assert!(err.to_string().contains("holds a delete marker"), "{err}");
    assert_eq!(fs::read(fx.dst()).unwrap(), dst_before);
    assert_src_in_place(&fx, &src_before);
    assert!(fx.staging_is_empty());

    // DST: a policy-accepted archive whose delete marker would dedupe SRC's real empty file.
    let fx = Fixture::new();
    foreign_with_anti(
        &fx.dst(),
        Some((DST_PW, 19)),
        true,
        &[("a.txt", b"alpha")],
        &["empty.dat"],
    );
    fx.make(&fx.src(), &src_key(), vec![file("empty.dat", b"")]);
    let (src_before, dst_before) = (fs::read(fx.src()).unwrap(), fs::read(fx.dst()).unwrap());
    let err = fx.merge().unwrap_err();
    assert!(
        matches!(
            &err,
            EngineError::Unmergeable { archive, entry, why: Unmergeable::DeleteMarker }
                if *archive == fx.dst() && entry == "empty.dat"
        ),
        "{err}"
    );
    assert_eq!(fs::read(fx.dst()).unwrap(), dst_before);
    assert_src_in_place(&fx, &src_before);
}

#[test]
fn duplicate_dst_name_is_refused() {
    let fx = Fixture::new();
    foreign(
        &fx.dst(),
        Some((DST_PW, 19)),
        true,
        &[("a.txt", b"first"), ("a.txt", b"second")],
    );
    fx.make(&fx.src(), &src_key(), vec![file("a.txt", b"first")]);
    let (src_before, dst_before) = (fs::read(fx.src()).unwrap(), fs::read(fx.dst()).unwrap());
    let err = fx.merge().unwrap_err();
    assert!(
        matches!(
            &err,
            EngineError::Unmergeable { archive, entry, why: Unmergeable::DuplicateName }
                if *archive == fx.dst() && entry == "a.txt"
        ),
        "{err}"
    );
    assert!(err.to_string().ends_with("twice; merge refuses it"), "{err}");
    assert_eq!(fs::read(fx.dst()).unwrap(), dst_before);
    assert_src_in_place(&fx, &src_before);
    assert!(fx.staging_is_empty());
}

#[test]
fn invalid_dst_name_is_refused() {
    // A policy-accepted DST holding a name `get` refuses: a no-op merge would dedupe SRC's entry
    // against it and delete SRC, leaving the entry in an archive lokr cannot read out.
    let fx = Fixture::new();
    foreign(
        &fx.dst(),
        Some((DST_PW, 19)),
        true,
        &[("b.txt", b"bravo"), ("dir/./c.txt", b"charlie")],
    );
    fx.make(&fx.src(), &src_key(), vec![file("b.txt", b"bravo")]);
    let (src_before, dst_before) = (fs::read(fx.src()).unwrap(), fs::read(fx.dst()).unwrap());
    let err = fx.merge().unwrap_err();
    assert!(
        matches!(
            &err,
            EngineError::Unmergeable { archive, entry, why: Unmergeable::InvalidName }
                if *archive == fx.dst() && entry == "dir/./c.txt"
        ),
        "{err}"
    );
    assert!(
        err.to_string()
            .ends_with("an invalid entry name (\"dir/./c.txt\"); merge refuses it"),
        "{err}"
    );
    assert_eq!(fs::read(fx.dst()).unwrap(), dst_before);
    assert_src_in_place(&fx, &src_before);
    assert!(fx.staging_is_empty());
}

#[test]
fn lokr_internal_src_is_refused_before_any_lock() {
    // DST's own temp name for this process is the one the write's temp-file setup would remove.
    for name in [
        names::temp_path(Path::new("dst.7z")),
        names::delete_staging_path(Path::new("src.7z")),
    ] {
        let fx = Fixture::new();
        fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
        let src = fx.root().join(&name);
        fx.make(&src, &src_key(), vec![file("b.txt", b"bravo")]);
        let (src_before, dst_before) = (fs::read(&src).unwrap(), fs::read(fx.dst()).unwrap());
        let locks_before = fs::read_dir(fx.locks().path()).unwrap().count();
        let err = merge(
            &src,
            Some(&src_key()),
            &fx.dst(),
            &dst_key(),
            &fx.staging(),
            &fx.locks(),
            &WriteHooks::none(),
            no_guard,
        )
        .unwrap_err();
        assert!(
            matches!(&err, EngineError::LokrInternalSource { archive } if *archive == src),
            "{}: {err}",
            name.display()
        );
        assert!(err.to_string().ends_with("lokr owns it, so it is not merged"), "{err}");
        assert_eq!(fs::read(&src).unwrap(), src_before, "{}", name.display());
        assert_eq!(fs::read(fx.dst()).unwrap(), dst_before, "{}", name.display());
        assert_eq!(
            fs::read_dir(fx.locks().path()).unwrap().count(),
            locks_before,
            "{}: no lock file created, so no lock taken",
            name.display()
        );
    }
}

#[test]
fn src_kept_when_its_delete_name_is_taken() {
    // A stranger at SRC's delete name: the no-replace rename in `stage_and_unlink` fails, so SRC
    // stays at its own path and the stranger is untouched.
    let fx = Fixture::new();
    fx.make(&fx.dst(), &dst_key(), vec![file("a.txt", b"alpha")]);
    fx.make(&fx.src(), &src_key(), vec![file("b.txt", b"bravo")]);
    let src_before = fs::read(fx.src()).unwrap();
    let staged = names::delete_staging_path(&fx.src());
    let squat = staged.clone();
    let hooks = WriteHooks {
        before_src_delete: Some(Box::new(move |_| fs::write(&squat, b"a stranger"))),
        ..WriteHooks::default()
    };
    let report = fx.merge_with(&hooks).unwrap();
    assert!(report.publish.as_ref().is_some_and(Publish::is_published));
    match &report.src {
        SrcOutcome::Kept { left_at, reason } => {
            assert_eq!(*left_at, fx.src());
            assert!(
                reason.starts_with(&format!("cannot rename SRC to {}:", staged.display())),
                "{reason}"
            );
        }
        other => panic!("SRC must be kept, got {other:?}"),
    }
    assert_eq!(fs::read(fx.src()).unwrap(), src_before, "SRC left as it was");
    assert_eq!(fs::read(&staged).unwrap(), b"a stranger");
    assert_eq!(
        contents(&fx.dst(), &dst_key()),
        expected(&[("a.txt", b"alpha"), ("b.txt", b"bravo")])
    );
}

#[test]
fn write_hooks_debug_names_the_src_delete_hook() {
    assert!(format!("{:?}", WriteHooks::none()).contains("before_src_delete: false"));
    let hooks = WriteHooks {
        before_src_delete: Some(Box::new(|_| Ok(()))),
        ..WriteHooks::default()
    };
    assert!(format!("{hooks:?}").contains("before_src_delete: true"), "{hooks:?}");
}
