//! `lokr rm` end to end on the Phase 1 corpus against a real `lokr-daemon`. Every archive is built
//! by `lokr add` from the corpus on disk; after each rm the archive is decoded with sevenz-rust2
//! and compared to the model, both ways, by kind and bytes, so every surviving entry is proved
//! byte-identical. Every daemon is reaped on drop.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Output, Stdio};
use std::time::{Duration, Instant};

use common::{Daemon, Env, STARTUP, corpus, text};
use lokr_core::engine::{self, ArchiveKey, ClashRule, EntrySource, NewEntry, WriteHooks};
use lokr_core::testdata::{self, Model};

const PW: &str = "Larkspur-Gantry-5521-remove";
const SEAM_HOOK_ENV: &str = "LOKR_TEST_SEAM_HOOK";

fn line() -> String {
    format!("{PW}\n")
}

/// The default corpus without its two files over 1 MiB: the boundary sizes around the 64 KiB read
/// prefix, the odd names, the 255-byte name and the 32-level path stay. The full corpus runs in
/// `rm_removes_named_entries_and_keeps_the_rest_byte_identical`.
fn small_corpus() -> Model {
    let mut model = testdata::default_corpus();
    for name in ["corpus/sizes/1mib-plus-7.bin", "corpus/sizes/8mib-plus-3.bin"] {
        model.remove(name).expect("corpus entry");
    }
    model
}

struct Fixture {
    env: Env,
    daemon: Option<Daemon>,
    archive: PathBuf,
    model: Model,
}

impl Fixture {
    /// A daemon (with `envs`), and `box.7z` added by `lokr add box.7z corpus` from `model`.
    fn with(model: Model, envs: &[(&str, &std::ffi::OsStr)]) -> Self {
        let env = Env::new();
        let daemon = env.start_daemon_with(envs);
        Self::added(env, daemon, model)
    }

    fn new(model: Model) -> Self {
        Self::with(model, &[])
    }

    fn added(env: Env, daemon: Daemon, model: Model) -> Self {
        let archive = env.work().join("box.7z");
        corpus::write_to(&env.work(), &model);
        let out = env.lokr(
            &["--password-stdin", "add", "box.7z", "corpus"],
            &format!("{PW}\n{PW}\n"),
        );
        assert!(out.status.success(), "add: {}", text(&out.stderr));
        assert!(!env.work().join("corpus").exists(), "add deletes every source");
        corpus::assert_archive_eq(&archive, PW, &model);
        Self {
            env,
            daemon: Some(daemon),
            archive,
            model,
        }
    }

    /// `lokr rm box.7z <args>`.
    fn rm(&self, args: &[&str]) -> Output {
        let mut all = vec!["--password-stdin", "rm", "box.7z"];
        all.extend_from_slice(args);
        self.env.lokr(&all, &line())
    }

    /// `lokr rm <args>` must exit 0; returns stdout.
    fn rm_ok(&self, args: &[&str]) -> String {
        let out = self.rm(args);
        assert!(
            out.status.success(),
            "rm {args:?} failed:\nstdout: {}\nstderr: {}",
            text(&out.stdout),
            text(&out.stderr)
        );
        text(&out.stdout)
    }

    /// `lokr rm <args>` must exit 1 and leave the archive byte-identical; returns stderr.
    fn rm_refused(&self, args: &[&str]) -> String {
        let before = fs::read(&self.archive).expect("archive");
        let out = self.rm(args);
        assert_eq!(
            out.status.code(),
            Some(1),
            "rm {args:?}:\nstdout: {}\nstderr: {}",
            text(&out.stdout),
            text(&out.stderr)
        );
        assert!(text(&out.stdout).is_empty(), "{}", text(&out.stdout));
        assert_eq!(fs::read(&self.archive).expect("archive"), before, "rm {args:?} wrote");
        text(&out.stderr)
    }

    /// Drop `names` from the model; the stdout of the rm that removed them must list exactly them.
    fn removed(&mut self, stdout: &str, names: &[String]) {
        assert_eq!(stdout, expected_stdout(&self.env.shown(&self.archive), names));
        for name in names {
            self.model
                .remove(name)
                .unwrap_or_else(|| panic!("{name} is not in the model"));
        }
        self.assert_archive();
    }

    fn assert_archive(&self) {
        corpus::assert_archive_eq(&self.archive, PW, &self.model);
    }

    /// Model names under (and including) `path`.
    fn subtree(&self, path: &str) -> Vec<String> {
        let prefix = format!("{path}/");
        self.model
            .entries()
            .keys()
            .filter(|name| *name == path || name.starts_with(&prefix))
            .cloned()
            .collect()
    }
}

/// `lokr rm`'s stdout for `names`, sorted, all listed.
/// `archive` as the rm line shows it (`Env::shown`).
fn expected_stdout(archive: &str, names: &[String]) -> String {
    let mut sorted = names.to_vec();
    sorted.sort();
    let mut out = format!("{archive}: removed {}\n", sorted.len());
    for name in sorted {
        out.push_str(&format!("  {name}\n"));
    }
    out
}

fn strings(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}

#[test]
fn rm_removes_named_entries_and_keeps_the_rest_byte_identical() {
    let mut fx = Fixture::new(testdata::default_corpus());
    let long = fx
        .model
        .entries()
        .keys()
        .find(|name| name.starts_with("corpus/long/") && name.len() > 200)
        .expect("the 255-byte name")
        .clone();
    // 65536.bin shares the first block with the 8 MiB file, which is re-encoded beside it. The
    // leading `./` and `/` forms are normalized as add names an entry.
    let out = fx.rm_ok(&[
        "corpus/sizes/65536.bin",
        "./corpus/names/résumé.pdf",
        "/corpus/sizes/zero.bin",
        &long,
    ]);
    fx.removed(
        &out,
        &[
            "corpus/sizes/65536.bin".to_string(),
            "corpus/names/résumé.pdf".to_string(),
            "corpus/sizes/zero.bin".to_string(),
            long,
        ],
    );
    assert!(
        fx.model.bytes("corpus/sizes/8mib-plus-3.bin").is_some(),
        "the 8 MiB survivor was compared"
    );
}

#[test]
fn rm_glob_matches_entry_names() {
    let mut fx = Fixture::new(small_corpus());
    let out = fx.rm_ok(&["--glob", "corpus/small/note-1?.txt", "corpus/sizes/*.bin"]);
    let mut expected: Vec<String> = (10..14).map(|i| format!("corpus/small/note-{i}.txt")).collect();
    expected.extend(strings(&[
        "corpus/sizes/zero.bin",
        "corpus/sizes/one.bin",
        "corpus/sizes/4095.bin",
        "corpus/sizes/65535.bin",
        "corpus/sizes/65536.bin",
        "corpus/sizes/65537.bin",
    ]));
    fx.removed(&out, &expected);
    assert!(
        fx.model.get("corpus/small/level2/note-10.txt").is_some(),
        "`?` and `*` stay within one segment"
    );
    assert!(fx.model.get("corpus/sizes/words-300k.txt").is_some());
}

#[test]
fn rm_literal_bracket_name_is_never_a_glob() {
    let mut fx = Fixture::new(small_corpus());
    let out = fx.rm_ok(&["corpus/names/report[1].pdf"]);
    fx.removed(&out, &strings(&["corpus/names/report[1].pdf"]));
    assert!(fx.model.get("corpus/names/report1.pdf").is_some());
    let err = fx.rm_refused(&["corpus/names/report[1].pdf"]);
    assert!(
        err.contains(&format!(
            "corpus/names/report[1].pdf matches no entry in {}",
            fx.env.shown(&fx.archive)
        )),
        "a retry is a loud no-match, never a glob onto report1.pdf: {err}"
    );
    fx.assert_archive();
}

#[test]
fn rm_glob_skips_hidden_names() {
    let mut fx = Fixture::new(small_corpus());
    let out = fx.rm_ok(&["--glob", "corpus/names/*.pdf"]);
    fx.removed(
        &out,
        &strings(&[
            "corpus/names/with space.pdf",
            "corpus/names/résumé.pdf",
            "corpus/names/report[1].pdf",
            "corpus/names/report1.pdf",
        ]),
    );
    assert!(
        fx.model.get("corpus/names/.hidden.pdf").is_some(),
        "`*` skips a hidden name"
    );
    let out = fx.rm_ok(&["--glob", "corpus/names/.*.pdf"]);
    fx.removed(&out, &strings(&["corpus/names/.hidden.pdf"]));
}

#[test]
fn rm_directory_removes_its_subtree() {
    let mut model = small_corpus();
    model.file(
        "corpus/small2/x.txt",
        testdata::compressible("corpus/small2/x.txt", 300),
    );
    model.add_parent_dirs();
    let mut fx = Fixture::new(model);

    // Implicit: a second archive of files only, so `corpus/small` is no entry, just a path. `lokr
    // add` names a file by its file name and a directory argument stores its dirs, so the archive
    // is written through the engine, as another 7z tool would.
    let files = strings(&[
        "corpus/small/note-00.txt",
        "corpus/small/level2/level3/note-12.txt",
        "corpus/small2/x.txt",
    ]);
    let mut implicit = Model::new();
    let mut entries = Vec::new();
    for name in &files {
        let bytes = fx.model.bytes(name).expect("corpus file").to_vec();
        implicit.file(name.clone(), bytes.clone());
        entries.push(NewEntry::File {
            name: name.clone(),
            source: EntrySource::Bytes(bytes),
        });
    }
    let implicit_archive = fx.env.work().join("implicit.7z");
    engine::add(
        &implicit_archive,
        &ArchiveKey::new(PW).expect("key"),
        entries,
        ClashRule::KeepBoth,
        &fx.env.locks(),
        &WriteHooks::none(),
    )
    .expect("implicit archive");
    corpus::assert_archive_eq(&implicit_archive, PW, &implicit);
    assert!(implicit.get("corpus/small").is_none(), "no explicit dir entry");

    // Explicit: `corpus/small` is a dir entry; the rm takes it and everything under it.
    let expected = fx.subtree("corpus/small");
    assert!(expected.contains(&"corpus/small".to_string()));
    assert!(expected.contains(&"corpus/small/level2/level3/note-12.txt".to_string()));
    let out = fx.rm_ok(&["corpus/small"]);
    fx.removed(&out, &expected);
    assert!(
        fx.model.get("corpus/small2/x.txt").is_some(),
        "corpus/small2 is not under corpus/small"
    );

    let out = fx
        .env
        .lokr(&["--password-stdin", "rm", "implicit.7z", "corpus/small"], &line());
    assert!(out.status.success(), "rm implicit: {}", text(&out.stderr));
    let under = strings(&["corpus/small/note-00.txt", "corpus/small/level2/level3/note-12.txt"]);
    assert_eq!(
        text(&out.stdout),
        expected_stdout(&fx.env.shown(&implicit_archive), &under)
    );
    for name in &under {
        implicit.remove(name);
    }
    corpus::assert_archive_eq(&implicit_archive, PW, &implicit);
}

#[test]
fn rm_glob_matching_a_dir_takes_its_subtree() {
    let mut fx = Fixture::new(small_corpus());
    let expected = fx.subtree("corpus/small/level2");
    assert!(expected.len() > 26, "level2 holds 13 notes and level3 with 13 more");
    let out = fx.rm_ok(&["--glob", "corpus/small/level?"]);
    fx.removed(&out, &expected);
    assert!(fx.model.get("corpus/small/note-00.txt").is_some());
}

#[test]
fn rm_no_match_exits_1_and_writes_nothing() {
    let fx = Fixture::new(small_corpus());
    let archive = fx.env.shown(&fx.archive);
    let err = fx.rm_refused(&["corpus/sizes/one.bin", "corpus/nope.bin"]);
    assert!(
        err.contains(&format!("corpus/nope.bin matches no entry in {archive}")),
        "one operand with no match writes nothing, though the other matched: {err}"
    );
    let err = fx.rm_refused(&["--glob", "corpus/sizes/*.zip"]);
    assert!(
        err.contains(&format!("corpus/sizes/*.zip matches no entry in {archive}")),
        "{err}"
    );
    let err = fx.rm_refused(&["corpus/../etc"]);
    assert!(
        err.contains("corpus/../etc is not a valid entry name: it has a `..` segment"),
        "{err}"
    );
}

#[test]
fn rm_last_entry_leaves_an_empty_archive() {
    let mut fx = Fixture::new(small_corpus());
    let everything: Vec<String> = fx.model.entries().keys().cloned().collect();
    let out = fx.rm_ok(&["corpus"]);
    fx.removed(&out, &everything);
    assert!(fx.model.is_empty());
    assert!(
        lokr_core::engine::header_is_encrypted(&fx.archive).expect("header"),
        "the empty archive keeps its encrypted header"
    );
    fs::write(fx.env.work().join("later.txt"), b"added after the archive emptied").expect("write");
    let out = fx
        .env
        .lokr(&["--password-stdin", "add", "box.7z", "later.txt"], &line());
    assert!(
        out.status.success(),
        "add to the emptied archive: {}",
        text(&out.stderr)
    );
    fx.model.file("later.txt", b"added after the archive emptied".to_vec());
    fx.assert_archive();
}

#[test]
fn rm_missing_archive_fails_before_any_password() {
    let env = Env::new();
    let daemon = env.start_daemon();
    // No password on stdin: a prompt would fail on the empty stdin, not with these errors.
    let out = env.lokr(&["--password-stdin", "rm", "nope.7z", "a.txt"], "");
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(
        err.contains(&format!("no archive at {}", env.shown(env.work().join("nope.7z")))),
        "{err}"
    );

    let plain = env.work().join("plain.7z");
    let mut writer = sevenz_rust2::ArchiveWriter::create(&plain).expect("create");
    writer
        .push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("a.txt"), Some(&b"alpha"[..]))
        .expect("push");
    writer.finish().expect("finish");
    let before = fs::read(&plain).expect("plain");
    let out = env.lokr(&["--password-stdin", "rm", "plain.7z", "a.txt"], "");
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(
        err.contains(&format!(
            "{} has a plaintext header; lokr does not write to it",
            env.shown(&plain)
        )),
        "{err}"
    );
    assert_eq!(fs::read(&plain).expect("plain"), before);

    let status = env.lokr(&["status"], "");
    assert!(
        text(&status.stdout).contains("\"unlocked\":[]"),
        "{}",
        text(&status.stdout)
    );
    drop(daemon);
}

#[test]
fn rm_refused_while_checked_out() {
    let mut fx = Fixture::new(small_corpus());
    let out = fx.env.lokr(&["--password-stdin", "checkout", "box.7z"], &line());
    assert!(out.status.success(), "checkout: {}", text(&out.stderr));
    let dir = PathBuf::from(text(&out.stdout).trim());
    let id = dir.file_name().expect("id").to_string_lossy().into_owned();

    // Archive-wide: even an entry the checkout never touched is refused.
    let err = fx.rm_refused(&["corpus/sizes/one.bin"]);
    assert!(
        err.contains(&format!(
            "{} has a live checkout ({id}); check it in first",
            fx.env.shown(&fx.archive)
        )),
        "{err}"
    );

    let out = fx.env.lokr(&["--password-stdin", "checkin", &id], &line());
    assert!(out.status.success(), "checkin: {}", text(&out.stderr));
    let out = fx.rm_ok(&["corpus/sizes/one.bin"]);
    fx.removed(&out, &strings(&["corpus/sizes/one.bin"]));
}

/// `lokr <args>` started in the background with the password on stdin.
fn spawn_lokr(env: &Env, args: &[&str]) -> Child {
    let mut child = env
        .command(env!("CARGO_BIN_EXE_lokr"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn lokr");
    use std::io::Write;
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(line().as_bytes())
        .expect("write stdin");
    child
}

fn wait_for(path: &Path, what: &str) {
    let deadline = Instant::now() + STARTUP;
    while !path.exists() {
        assert!(Instant::now() < deadline, "{what} never happened");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn rm_waits_for_a_checkout_in_progress() {
    let env = Env::new();
    let (paused, resume) = (env.root().join("paused"), env.root().join("resume"));
    let script = env.root().join("seam.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nif [ \"$1\" = before-track ]; then\n  : > '{}'\n  while [ ! -e '{}' ]; do sleep 0.05; done\nfi\n",
            paused.display(),
            resume.display()
        ),
    )
    .expect("write seam");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod seam");
    let daemon = env.start_daemon_with(&[(SEAM_HOOK_ENV, script.as_os_str())]);
    let mut fx = Fixture::added(env, daemon, small_corpus());
    let before = fs::read(&fx.archive).expect("archive");

    // The checkout extracts, then pauses before it is registered, holding the archive lock.
    let checkout = spawn_lokr(&fx.env, &["--password-stdin", "checkout", "box.7z"]);
    wait_for(&paused, "the checkout's pause");
    let mut rm = spawn_lokr(&fx.env, &["--password-stdin", "rm", "box.7z", "corpus/sizes/one.bin"]);
    std::thread::sleep(Duration::from_millis(1000));
    assert!(
        rm.try_wait().expect("try_wait").is_none(),
        "rm finished while a checkout was between extract and registration"
    );
    assert_eq!(
        fs::read(&fx.archive).expect("archive"),
        before,
        "nothing written meanwhile"
    );

    fs::write(&resume, b"").expect("resume");
    let out = checkout.wait_with_output().expect("checkout");
    assert!(out.status.success(), "checkout: {}", text(&out.stderr));
    let id = PathBuf::from(text(&out.stdout).trim())
        .file_name()
        .expect("id")
        .to_string_lossy()
        .into_owned();
    let out = rm.wait_with_output().expect("rm");
    assert_eq!(out.status.code(), Some(1), "rm: {}", text(&out.stdout));
    let err = text(&out.stderr);
    assert!(
        err.contains(&format!(
            "{} has a live checkout ({id}); check it in first",
            fx.env.shown(&fx.archive)
        )),
        "{err}"
    );
    assert_eq!(fs::read(&fx.archive).expect("archive"), before);
    fx.assert_archive();
    fx.daemon.take();
}
