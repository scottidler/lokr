//! `lokr mv` end to end against a real `lokr-daemon`: a rename or a move into a directory renames
//! every entry of each subtree without changing a byte, `ls` and `get` see the new names, and every
//! refusal (an existing target, `FROM == TO`, a dir into itself, two sources on one target,
//! overlapping sources, a live checkout) exits 1 with the archive's sha256 unchanged.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use common::{Env, corpus, text};
use lokr_core::digest::Sha256Digest;
use lokr_core::engine::{self, ArchiveKey, ClashRule, EntrySource, NewEntry, WriteHooks};
use lokr_core::testdata::Model;

const PW: &str = "Heron-Basalt-4417-moving";

fn line() -> String {
    format!("{PW}\n")
}

fn file(name: &str, bytes: &[u8]) -> NewEntry {
    NewEntry::File {
        name: name.to_string(),
        source: EntrySource::Bytes(bytes.to_vec()),
    }
}

fn dir(name: &str) -> NewEntry {
    NewEntry::Dir { name: name.to_string() }
}

/// The fixture's entries, as one batch per block with data.
fn batches() -> Vec<Vec<NewEntry>> {
    vec![
        vec![
            file("trip/a.jpg", b"alpha jpeg bytes"),
            file("trip/b.jpg", b"bravo jpeg bytes"),
        ],
        vec![
            dir("docs"),
            file("docs/x.pdf", b"%PDF x"),
            file("empty.txt", b""),
            dir("hollow"),
        ],
    ]
}

/// The same entries as a model.
fn model() -> Model {
    let mut model = Model::new();
    model
        .file("trip/a.jpg", b"alpha jpeg bytes".to_vec())
        .file("trip/b.jpg", b"bravo jpeg bytes".to_vec())
        .dir("docs")
        .file("docs/x.pdf", b"%PDF x".to_vec())
        .file("empty.txt", Vec::new())
        .dir("hollow");
    model
}

/// `model` with `from` renamed to `to`.
fn renamed(mut model: Model, pairs: &[(&str, &str)]) -> Model {
    for (from, to) in pairs {
        let entry = model.remove(from).unwrap_or_else(|| panic!("{from} not in the model"));
        match entry.file_len() {
            None => {
                model.dir(*to);
            }
            Some(_) => {
                let bytes = model_bytes(&entry);
                model.file(*to, bytes);
            }
        }
    }
    model
}

fn model_bytes(entry: &lokr_core::testdata::ModelEntry) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Some(mut reader) = entry.reader() {
        std::io::copy(&mut reader, &mut bytes).expect("read model entry");
    }
    bytes
}

struct Fixture {
    env: Env,
    daemon: Option<common::Daemon>,
    archive: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let env = Env::new();
        let daemon = env.start_daemon();
        let archive = env.work().join("box.7z");
        for batch in batches() {
            engine::add(
                &archive,
                &ArchiveKey::new(PW).expect("key"),
                batch,
                ClashRule::Replace,
                &env.locks(),
                &WriteHooks::none(),
            )
            .expect("build archive");
        }
        corpus::assert_archive_eq(&archive, PW, &model());
        Self {
            env,
            daemon: Some(daemon),
            archive,
        }
    }

    fn mv(&self, args: &[&str]) -> Output {
        let mut all = vec!["--password-stdin", "mv", "box.7z"];
        all.extend_from_slice(args);
        self.env.lokr(&all, &line())
    }

    fn mv_ok(&self, args: &[&str]) -> String {
        let out = self.mv(args);
        assert!(
            out.status.success(),
            "mv {args:?} failed:\nstdout: {}\nstderr: {}",
            text(&out.stdout),
            text(&out.stderr)
        );
        text(&out.stdout)
    }

    /// `lokr mv <args>` must exit 1 in the house shape and leave the archive's sha256 unchanged;
    /// returns stderr.
    fn mv_refused(&self, args: &[&str]) -> String {
        let before = sha256(&self.archive);
        let out = self.mv(args);
        assert_eq!(
            out.status.code(),
            Some(1),
            "mv {args:?}:\nstdout: {}\nstderr: {}",
            text(&out.stdout),
            text(&out.stderr)
        );
        assert!(text(&out.stdout).is_empty(), "{}", text(&out.stdout));
        let err = text(&out.stderr);
        assert!(err.starts_with("Error: ") && !err.contains("Location:"), "{err}");
        assert_eq!(sha256(&self.archive), before, "mv {args:?} changed the archive");
        err
    }

    /// `ls --format json` names, sorted.
    fn listed(&self) -> Vec<String> {
        let out = self
            .env
            .lokr(&["--password-stdin", "ls", "--format", "json", "box.7z"], &line());
        assert!(out.status.success(), "ls: {}", text(&out.stderr));
        let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("ls json");
        json["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| entry["name"].as_str().expect("name").to_string())
            .collect()
    }

    fn shown(&self) -> String {
        self.env.shown(&self.archive)
    }
}

fn sha256(path: &Path) -> Sha256Digest {
    Sha256Digest::of(&fs::read(path).expect("read archive"))
}

#[test]
fn mv_into_a_new_dir_keeps_the_bytes_under_the_new_name() {
    let fx = Fixture::new();
    let out = fx.mv_ok(&["trip/a.jpg", "2024/"]);
    assert_eq!(out, format!("{}: moved 1\n  trip/a.jpg -> 2024/a.jpg\n", fx.shown()));

    let listed = fx.listed();
    assert!(listed.contains(&"2024/a.jpg".to_string()), "{listed:?}");
    assert!(
        listed.contains(&"2024".to_string()),
        "the missing parent is a dir entry: {listed:?}"
    );
    assert!(!listed.contains(&"trip/a.jpg".to_string()), "{listed:?}");

    let out_dir = fx.env.work().join("out");
    fs::create_dir(&out_dir).expect("mkdir out");
    let got = fx.env.lokr(
        &["--password-stdin", "get", "-o", "out", "box.7z", "2024/a.jpg"],
        &line(),
    );
    assert!(got.status.success(), "get: {}", text(&got.stderr));
    assert_eq!(
        Sha256Digest::of(&fs::read(out_dir.join("a.jpg")).expect("got a.jpg")),
        Sha256Digest::of(b"alpha jpeg bytes"),
        "get returns the original bytes"
    );
    let mut want = renamed(model(), &[("trip/a.jpg", "2024/a.jpg")]);
    want.dir("2024");
    corpus::assert_archive_eq(&fx.archive, PW, &want);
    let log = text(&fs::read(fx.env.root().join("data/lokr/logs/lokr-daemon.log")).unwrap_or_default());
    assert!(
        log.contains("renamed 1, created 1 dirs (0 decoded, 2 raw-copied blocks)"),
        "a move decodes no block: {log}"
    );
}

#[test]
fn mv_renames_one_entry_and_moves_several_into_an_existing_dir() {
    let fx = Fixture::new();
    let out = fx.mv_ok(&["trip/b.jpg", "trip/bravo.jpg"]);
    assert_eq!(
        out,
        format!("{}: moved 1\n  trip/b.jpg -> trip/bravo.jpg\n", fx.shown())
    );

    // Empty files and empty dirs move too; `docs` is an explicit dir, so no slash is needed.
    let out = fx.mv_ok(&["empty.txt", "hollow", "docs"]);
    assert_eq!(
        out,
        format!(
            "{}: moved 2\n  empty.txt -> docs/empty.txt\n  hollow -> docs/hollow\n",
            fx.shown()
        )
    );
    // An implicit dir (no dir entry) is a directory target as well, and takes its subtree.
    let out = fx.mv_ok(&["docs", "trip"]);
    assert_eq!(
        out,
        format!(
            "{}: moved 4\n  docs -> trip/docs\n  docs/empty.txt -> trip/docs/empty.txt\n  docs/hollow -> trip/docs/hollow\n  docs/x.pdf -> trip/docs/x.pdf\n",
            fx.shown()
        )
    );
    let want = renamed(
        model(),
        &[
            ("trip/b.jpg", "trip/bravo.jpg"),
            ("empty.txt", "trip/docs/empty.txt"),
            ("hollow", "trip/docs/hollow"),
            ("docs", "trip/docs"),
            ("docs/x.pdf", "trip/docs/x.pdf"),
        ],
    );
    corpus::assert_archive_eq(&fx.archive, PW, &want);
}

#[test]
fn mv_onto_an_existing_name_exits_1_and_changes_nothing() {
    let fx = Fixture::new();
    let err = fx.mv_refused(&["trip/a.jpg", "trip/b.jpg"]);
    assert_eq!(
        err,
        format!(
            "Error: trip/b.jpg already exists in {}; nothing was moved\n",
            fx.shown()
        )
    );
    corpus::assert_archive_eq(&fx.archive, PW, &model());
}

#[test]
fn mv_refusals_leave_the_archive_unchanged() {
    let fx = Fixture::new();
    let cases: &[(&[&str], &str)] = &[
        (&["trip/a.jpg", "trip/"], "trip/a.jpg is already trip/a.jpg"),
        (&["trip", "trip/sub/"], "cannot move trip into itself (trip/sub/trip)"),
        (
            &["trip", "docs", "x"],
            "moving several entries needs a directory: x is not a directory",
        ),
        (
            &["trip/a.jpg", "trip", "docs/"],
            "trip/a.jpg is inside trip, which is also moved",
        ),
        (
            &["trip/a.jpg", "./trip/a.jpg", "new/"],
            "trip/a.jpg and ./trip/a.jpg would both move to new/a.jpg",
        ),
        (&["nope.jpg", "docs/"], "nope.jpg matches no entry in"),
        (&["trip/a.jpg", "../out"], "../out is not a valid entry name"),
    ];
    for (args, want) in cases {
        let err = fx.mv_refused(args);
        assert!(err.contains(want), "mv {args:?}: {err}");
    }
    corpus::assert_archive_eq(&fx.archive, PW, &model());
}

#[test]
fn mv_is_refused_while_checked_out() {
    let fx = Fixture::new();
    let out = fx.env.lokr(&["--password-stdin", "checkout", "box.7z"], &line());
    assert!(out.status.success(), "checkout: {}", text(&out.stderr));
    let dir = PathBuf::from(text(&out.stdout).trim());
    let id = dir.file_name().expect("id").to_string_lossy().into_owned();

    let err = fx.mv_refused(&["trip/a.jpg", "2024/"]);
    assert!(
        err.contains(&format!("{} has a live checkout ({id}); check it in first", fx.shown())),
        "{err}"
    );
    let out = fx.env.lokr(&["--password-stdin", "checkin", &id], &line());
    assert!(out.status.success(), "checkin: {}", text(&out.stderr));
    fx.mv_ok(&["trip/a.jpg", "2024/"]);
}

#[test]
fn mv_of_a_missing_archive_fails_before_any_password() {
    let fx = Fixture::new();
    let out = fx.env.lokr(&["mv", "nope.7z", "a", "b"], "");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        format!("Error: no archive at {}\n", fx.env.shown(fx.env.work().join("nope.7z")))
    );
    drop(fx.daemon);
}
