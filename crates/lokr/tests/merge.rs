//! Phase 6 end to end: `lokr merge SRC DST` against a real `lokr-daemon`. SRC is decoded with its
//! own key and staged only under `$XDG_RUNTIME_DIR/lokr/merge/`; DST's blocks are copied raw and
//! the new entries are one block under DST's key. Every daemon is reaped on drop.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use common::{Env, text};
use lokr_core::collision::{SuffixForm, conflict_name};
use lokr_core::digest::Sha256Digest;
use lokr_core::engine::{self, ArchiveKey, ClashRule, EngineError, EntrySource, NewEntry, WriteHooks};
use lokr_core::names;
use sevenz_rust2::encoder_options::AesEncoderOptions;
use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, Password, SourceReader};

const SRC_PW: &str = "Lantern-Basalt-4417-source";
const DST_PW: &str = "Orchid-Granite-9052-destination";

fn key(password: &str) -> ArchiveKey {
    ArchiveKey::new(password).expect("key")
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

/// A lokr archive `name` in the work dir.
fn make(env: &Env, name: &str, password: &str, entries: Vec<NewEntry>) -> PathBuf {
    let path = env.work().join(name);
    engine::add(
        &path,
        &key(password),
        entries,
        ClashRule::Replace,
        &env.locks(),
        &WriteHooks::none(),
    )
    .expect("make archive");
    path
}

/// Run `lokr merge` with no passwords on stdin: a refusal must come before any password is read.
fn refused(env: &Env, src: &Path, dst: &Path) -> String {
    let out = merge(env, &src.display().to_string(), &dst.display().to_string(), "");
    assert_eq!(out.status.code(), Some(1), "stdout: {}", text(&out.stdout));
    text(&out.stderr)
}

/// A symlink SRC is refused up front, not by the engine's generic open error; the link, its
/// target and DST are untouched.
#[test]
fn merge_refuses_a_symlink_src() {
    let env = Env::new();
    let target = make(&env, "target.7z", SRC_PW, vec![file("a.txt", b"alpha")]);
    let dst = make(&env, "dst.7z", DST_PW, vec![file("b.txt", b"bravo")]);
    let link = env.work().join("link.7z");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");
    let (target_before, dst_before) = (fs::read(&target).expect("target"), fs::read(&dst).expect("dst"));
    let daemon = env.start_daemon();

    let err = refused(&env, &link, &dst);
    assert!(
        err.contains("is a symlink; lokr merges only regular archive files"),
        "{err}"
    );
    assert!(fs::symlink_metadata(&link).expect("link").file_type().is_symlink());
    assert_eq!(fs::read(&target).expect("target"), target_before);
    assert_eq!(fs::read(&dst).expect("dst"), dst_before);
    drop(daemon);
}

/// SRC named like a lokr temp or delete staging file is refused: the engine's temp-file creation
/// would otherwise remove it.
#[test]
fn merge_refuses_a_lokr_internal_src() {
    let env = Env::new();
    let dst = make(&env, "dst.7z", DST_PW, vec![file("b.txt", b"bravo")]);
    let dst_before = fs::read(&dst).expect("dst");
    let daemon = env.start_daemon();
    for name in [".dst.7z.lokr-tmp-1234", ".src.7z.lokr-del-1234"] {
        let src = make(&env, name, SRC_PW, vec![file("a.txt", b"alpha")]);
        let src_before = fs::read(&src).expect("src");
        let err = refused(&env, &src, &dst);
        assert!(
            err.contains("is a lokr temp file or a delete staging file"),
            "{name}: {err}"
        );
        assert_eq!(fs::read(&src).expect("src"), src_before, "{name}");
        assert_eq!(fs::read(&dst).expect("dst"), dst_before, "{name}");
    }
    drop(daemon);
}

/// An archive under lokr's runtime dir as SRC is refused, as it is as DST.
#[test]
fn merge_refuses_a_src_under_the_runtime_dir() {
    let env = Env::new();
    let dst = make(&env, "dst.7z", DST_PW, vec![file("b.txt", b"bravo")]);
    let daemon = env.start_daemon();
    let src = env.root().join("run/lokr/src.7z");
    engine::add(
        &src,
        &key(SRC_PW),
        vec![file("a.txt", b"alpha")],
        ClashRule::Replace,
        &env.locks(),
        &WriteHooks::none(),
    )
    .expect("make src");
    let (src_before, dst_before) = (fs::read(&src).expect("src"), fs::read(&dst).expect("dst"));

    let err = refused(&env, &src, &dst);
    assert!(err.contains("is under lokr's runtime dir"), "{err}");
    assert_eq!(fs::read(&src).expect("src"), src_before);
    assert_eq!(fs::read(&dst).expect("dst"), dst_before);
    drop(daemon);
}

/// A symlink DST is refused: the no-op durability fsync would sync the link's directory.
#[test]
fn merge_refuses_a_symlink_dst() {
    let env = Env::new();
    let src = make(&env, "src.7z", SRC_PW, vec![file("a.txt", b"alpha")]);
    let target = make(&env, "target.7z", DST_PW, vec![file("b.txt", b"bravo")]);
    let link = env.work().join("link.7z");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");
    let (src_before, target_before) = (fs::read(&src).expect("src"), fs::read(&target).expect("target"));
    let daemon = env.start_daemon();

    let err = refused(&env, &src, &link);
    assert!(
        err.contains("is a symlink; lokr merges only regular archive files"),
        "{err}"
    );
    assert_eq!(fs::read(&src).expect("src"), src_before);
    assert_eq!(fs::read(&target).expect("target"), target_before);
    drop(daemon);
}

/// SRC kept at its own path: the merge succeeded and DST holds the entries, but a file already
/// sits at SRC's delete name for the daemon's pid, so the no-replace rename fails. That holds for
/// any uid, root included (a read-only directory does not stop root). The CLI prints the merge
/// lines and exits 1 naming the reason.
#[test]
fn merge_exits_one_when_src_cannot_be_deleted() {
    let env = Env::new();
    let src = make(&env, "src.7z", SRC_PW, vec![file("a.txt", b"alpha")]);
    let dst = make(&env, "dst.7z", DST_PW, vec![file("b.txt", b"bravo")]);
    let daemon = env.start_daemon();
    let pid = u32::try_from(daemon.pid().as_raw()).expect("pid");
    let squat = names::delete_staging_path_for_pid(&src, pid);
    fs::write(&squat, b"a stranger").expect("squat the delete name");
    let src_before = fs::read(&src).expect("src");

    let out = merge(
        &env,
        &src.display().to_string(),
        &dst.display().to_string(),
        &format!("{SRC_PW}\n{DST_PW}\n"),
    );
    assert_eq!(out.status.code(), Some(1), "stdout: {}", text(&out.stdout));
    assert!(
        text(&out.stdout).contains("added 1, renamed 0, deduped 0"),
        "{}",
        text(&out.stdout)
    );
    let err = text(&out.stderr);
    assert!(
        err.contains("/src.7z merged but not deleted: cannot rename SRC to "),
        "{err}"
    );
    assert_eq!(fs::read(&src).expect("src"), src_before, "SRC must stay where it was");
    assert_eq!(fs::read(&squat).expect("squat"), b"a stranger");
    assert_eq!(archived(&dst, DST_PW).len(), 2);
    drop(daemon);
}

/// A directory as SRC or as DST is not a regular file: refused before any password, nothing
/// written.
#[test]
fn merge_refuses_a_directory_src() {
    let env = Env::new();
    let dst = make(&env, "dst.7z", DST_PW, vec![file("b.txt", b"bravo")]);
    let src = env.work().join("src.7z");
    fs::create_dir(&src).expect("dir src");
    let dst_before = fs::read(&dst).expect("dst");
    let daemon = env.start_daemon();

    let err = refused(&env, &src, &dst);
    assert!(err.contains("(SRC) is not a regular file"), "{err}");
    assert!(src.is_dir());
    assert_eq!(fs::read(&dst).expect("dst"), dst_before);
    drop(daemon);
}

#[test]
fn merge_refuses_a_directory_dst() {
    let env = Env::new();
    let src = make(&env, "src.7z", SRC_PW, vec![file("a.txt", b"alpha")]);
    let dst = env.work().join("dst.7z");
    fs::create_dir(&dst).expect("dir dst");
    let src_before = fs::read(&src).expect("src");
    let daemon = env.start_daemon();

    let err = refused(&env, &src, &dst);
    assert!(err.contains("(DST) is not a regular file"), "{err}");
    assert!(dst.is_dir());
    assert_eq!(fs::read(&src).expect("src"), src_before);
    drop(daemon);
}

/// Audit round 3 finding 5: a merge DST under `$XDG_RUNTIME_DIR/lokr/` is refused before any
/// password is asked for or any byte written.
#[test]
fn merge_refuses_a_dst_under_the_runtime_dir() {
    let env = Env::new();
    let src = make(&env, "src.7z", SRC_PW, vec![file("a.txt", b"alpha")]);
    let daemon = env.start_daemon();
    let dst = env.root().join("run/lokr/dst.7z");
    engine::add(
        &dst,
        &key(DST_PW),
        vec![file("b.txt", b"bravo")],
        ClashRule::Replace,
        &env.locks(),
        &WriteHooks::none(),
    )
    .expect("make dst");
    let before = fs::read(&dst).expect("dst");

    let src_arg = src.display().to_string();
    let dst_arg = dst.display().to_string();
    let out = env.lokr(&["--password-stdin", "merge", &src_arg, &dst_arg], "");
    assert_eq!(out.status.code(), Some(1), "stdout: {}", text(&out.stdout));
    let err = text(&out.stderr);
    assert!(err.contains("is under lokr's runtime dir"), "{err}");
    assert_eq!(fs::read(&dst).expect("dst"), before);
    drop(daemon);
}

/// A 7z written by sevenz directly: `aes` is `(password, num_cycles_power)`.
fn foreign(env: &Env, name: &str, aes: Option<(&str, u8)>, encrypt_header: bool, files: &[(&str, &[u8])]) -> PathBuf {
    let path = env.work().join(name);
    let mut writer = ArchiveWriter::create(&path).expect("create");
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
    writer.push_archive_entries(entries, readers).expect("push");
    writer.finish().expect("finish");
    path
}

/// Every file entry of `archive` with its content digest.
fn archived(archive: &Path, password: &str) -> BTreeMap<String, Sha256Digest> {
    let mut open = engine::open(archive, &key(password)).expect("open archive");
    let names = open.entries().into_iter().map(|e| e.name).collect();
    open.hash_entries(&names).expect("hash entries").digests
}

fn entry_names(archive: &Path, password: &str) -> Vec<String> {
    engine::open(archive, &key(password))
        .expect("open archive")
        .entries()
        .into_iter()
        .map(|e| e.name)
        .collect()
}

fn expected(pairs: &[(&str, &[u8])]) -> BTreeMap<String, Sha256Digest> {
    pairs.iter().map(|(n, b)| (n.to_string(), sha(b))).collect()
}

fn merge(env: &Env, src: &str, dst: &str, stdin: &str) -> std::process::Output {
    env.lokr(&["--password-stdin", "merge", src, dst], stdin)
}

fn merge_ok(env: &Env, src: &str, dst: &str, stdin: &str) -> String {
    let out = merge(env, src, dst, stdin);
    assert!(
        out.status.success(),
        "merge: {}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    text(&out.stdout)
}

fn staging_root(env: &Env) -> PathBuf {
    env.root().join("run/lokr/merge")
}

/// No plaintext left behind: the staging root exists and is empty.
fn assert_staging_empty(env: &Env) {
    let left: Vec<_> = fs::read_dir(staging_root(env))
        .expect("staging root")
        .map(|e| e.expect("entry").path())
        .collect();
    assert!(left.is_empty(), "staging left behind: {left:?}");
}

fn cli_log(env: &Env) -> String {
    text(&fs::read(env.root().join("data/lokr/logs/lokr.log")).unwrap_or_default())
}

#[test]
fn merge_identical_entry_once() {
    let env = Env::new();
    let dst = make(
        &env,
        "dst.7z",
        SRC_PW,
        vec![file("same.txt", b"same bytes"), file("x.txt", b"only in dst")],
    );
    let src = make(
        &env,
        "src.7z",
        SRC_PW,
        vec![file("same.txt", b"same bytes"), file("b.txt", b"only in src")],
    );
    let daemon = env.start_daemon();

    // One password: DST's key is found by probing with SRC's.
    let stdout = merge_ok(&env, "src.7z", "dst.7z", &format!("{SRC_PW}\n"));
    assert!(
        stdout.contains(&format!(
            "merged {} into {}: added 1, renamed 0, deduped 1",
            env.shown(&src),
            env.shown(&dst)
        )),
        "{stdout}"
    );
    assert_eq!(
        archived(&dst, SRC_PW),
        expected(&[
            ("b.txt", b"only in src"),
            ("same.txt", b"same bytes"),
            ("x.txt", b"only in dst")
        ])
    );
    let names = entry_names(&dst, SRC_PW);
    assert_eq!(names.iter().filter(|n| *n == "same.txt").count(), 1, "{names:?}");
    assert!(!src.exists(), "SRC is deleted once DST holds every entry");
    assert_staging_empty(&env);
    drop(daemon);
}

#[test]
fn merge_conflict_renames_incoming() {
    let env = Env::new();
    let dst = make(&env, "dst.7z", DST_PW, vec![file("dir/a.pdf", b"dst version")]);
    make(&env, "src.7z", DST_PW, vec![file("dir/a.pdf", b"src version")]);
    let daemon = env.start_daemon();

    let stdout = merge_ok(&env, "src.7z", "dst.7z", &format!("{DST_PW}\n"));
    let renamed = conflict_name("dir/a.pdf", &sha(b"src version"), SuffixForm::Short);
    assert!(stdout.contains("added 0, renamed 1, deduped 0"), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "dir/a.pdf holds other content in {}; the incoming entry is saved as {renamed}",
            env.shown(&dst)
        )),
        "{stdout}"
    );
    assert_eq!(
        archived(&dst, DST_PW),
        expected(&[("dir/a.pdf", b"dst version"), (&renamed, b"src version")])
    );
    assert!(
        renamed.starts_with("dir/a.lokr-") && renamed.ends_with(".pdf"),
        "{renamed}"
    );
    drop(daemon);
}

#[test]
fn merge_conflict_with_occupied_suffix() {
    let env = Env::new();
    let incoming = sha(b"incoming");
    let short = conflict_name("a.txt", &incoming, SuffixForm::Short);
    let full = conflict_name("a.txt", &incoming, SuffixForm::Full);
    let dst = make(
        &env,
        "dst.7z",
        DST_PW,
        vec![file("a.txt", b"dst a"), file(&short, b"occupant")],
    );
    make(&env, "src.7z", DST_PW, vec![file("a.txt", b"incoming")]);
    // The first merge consumes src.7z: the blocked merge gets its own copy.
    let blocked_src = make(&env, "blocked-src.7z", DST_PW, vec![file("a.txt", b"incoming")]);
    let blocked_src_before = fs::read(&blocked_src).expect("read blocked src");
    // The full-hash name is taken too: an error before anything is written.
    let blocked = make(
        &env,
        "blocked.7z",
        DST_PW,
        vec![
            file("a.txt", b"dst a"),
            file(&short, b"occupant"),
            file(&full, b"another occupant"),
        ],
    );
    let blocked_before = fs::read(&blocked).expect("read blocked");
    let daemon = env.start_daemon();

    let stdout = merge_ok(&env, "src.7z", "dst.7z", &format!("{DST_PW}\n"));
    assert!(stdout.contains(&format!("saved as {full}")), "{stdout}");
    assert_eq!(
        archived(&dst, DST_PW),
        expected(&[("a.txt", b"dst a"), (&short, b"occupant"), (&full, b"incoming")])
    );

    let out = merge(&env, "blocked-src.7z", "blocked.7z", &format!("{DST_PW}\n"));
    assert_eq!(out.status.code(), Some(1));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains(&format!("{full:?} is already taken by different content")),
        "{stderr}"
    );
    assert_eq!(
        fs::read(&blocked).expect("read blocked"),
        blocked_before,
        "DST not rewritten"
    );
    assert_eq!(
        fs::read(&blocked_src).expect("read blocked src"),
        blocked_src_before,
        "a failed merge keeps SRC"
    );
    assert_staging_empty(&env);
    drop(daemon);
}

/// The second merge of the same entries finds DST already holding everything: DST is not
/// rewritten, and that SRC is deleted too.
#[test]
fn merge_twice_is_idempotent() {
    let env = Env::new();
    let dst = make(&env, "dst.7z", DST_PW, vec![file("a.txt", b"dst a")]);
    let entries = || {
        vec![
            file("a.txt", b"src a"),
            file("b.txt", b"bravo"),
            file("empty.dat", b""),
            NewEntry::Dir { name: "hollow".into() },
        ]
    };
    let src = make(&env, "src.7z", DST_PW, entries());
    let daemon = env.start_daemon();

    let first = merge_ok(&env, "src.7z", "dst.7z", &format!("{DST_PW}\n"));
    assert!(first.contains("added 3, renamed 1, deduped 0"), "{first}");
    assert!(!src.exists(), "the first merge consumed SRC");
    let after_first = fs::read(&dst).expect("read dst");
    let names_after_first = entry_names(&dst, DST_PW);

    // A fresh SRC holding the same entries. The key is cached now: no password is read.
    make(&env, "src.7z", DST_PW, entries());
    let second = merge_ok(&env, "src.7z", "dst.7z", "");
    assert!(second.contains("added 0, renamed 0, deduped 4"), "{second}");
    assert_eq!(fs::read(&dst).expect("read dst"), after_first, "DST byte-identical");
    assert_eq!(entry_names(&dst, DST_PW), names_after_first);
    assert!(!src.exists(), "a merge that writes nothing still deletes SRC");
    assert_staging_empty(&env);
    drop(daemon);
}

#[test]
fn merge_across_passwords_opens_with_dst_key() {
    let env = Env::new();
    let dst = make(&env, "dst.7z", DST_PW, vec![file("a.txt", b"alpha")]);
    make(
        &env,
        "src.7z",
        SRC_PW,
        vec![file("b.txt", b"bravo"), file("c.txt", b"charlie")],
    );
    let daemon = env.start_daemon();

    // Exactly two lines: one prompt per archive.
    let stdout = merge_ok(&env, "src.7z", "dst.7z", &format!("{SRC_PW}\n{DST_PW}\n"));
    assert!(stdout.contains("added 2, renamed 0, deduped 0"), "{stdout}");
    assert_eq!(
        cli_log(&env).matches("send: Unlock").count(),
        2,
        "prompted at most twice"
    );

    assert_eq!(
        archived(&dst, DST_PW),
        expected(&[("a.txt", b"alpha"), ("b.txt", b"bravo"), ("c.txt", b"charlie")])
    );
    let err = engine::open(&dst, &key(SRC_PW)).expect_err("SRC's key must not open DST");
    assert!(matches!(err, EngineError::WrongPassword { .. }), "{err}");
    assert!(engine::open_accepted(&dst, &key(DST_PW)).is_ok(), "DST stays accepted");
    drop(daemon);
}

#[test]
fn merge_refuses_weak_dst() {
    let env = Env::new();
    let src = make(&env, "src.7z", SRC_PW, vec![file("b.txt", b"bravo")]);
    let src_before = fs::read(&src).expect("read src");
    let weak = foreign(&env, "weak.7z", Some((DST_PW, 8)), true, &[("a.txt", b"alpha")]);
    let weak_before = fs::read(&weak).expect("read weak");
    let open = foreign(&env, "open.7z", Some((DST_PW, 19)), false, &[("a.txt", b"alpha")]);
    let open_before = fs::read(&open).expect("read open");
    let daemon = env.start_daemon();

    let out = merge(&env, "src.7z", "weak.7z", &format!("{SRC_PW}\n{DST_PW}\n"));
    assert_eq!(out.status.code(), Some(1));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("is refused by the archive policy: block 0 uses a weak key derivation (num_cycles_power 8"),
        "{stderr}"
    );
    assert_eq!(fs::read(&weak).expect("read weak"), weak_before, "weak DST untouched");

    // A plaintext-header DST is refused before any password is asked for.
    let out = merge(&env, "src.7z", "open.7z", "");
    assert_eq!(out.status.code(), Some(1));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("is refused by the archive policy: its header is not encrypted"),
        "{stderr}"
    );
    assert_eq!(fs::read(&open).expect("read open"), open_before);
    assert_eq!(fs::read(&src).expect("read src"), src_before, "SRC untouched");
    assert_staging_empty(&env);
    drop(daemon);
}

#[test]
fn merge_same_archive_is_an_error_before_any_password() {
    let env = Env::new();
    let dst = make(&env, "box.7z", DST_PW, vec![file("a.txt", b"alpha")]);
    fs::create_dir(env.work().join("sub")).expect("mkdir");
    let before = fs::read(&dst).expect("read");
    let daemon = env.start_daemon();

    for src in ["./box.7z", "sub/../box.7z"] {
        let out = merge(&env, src, "box.7z", "");
        assert_eq!(out.status.code(), Some(1), "{src}");
        let stderr = text(&out.stderr);
        assert!(
            stderr.contains(&format!("cannot merge {} into itself", env.shown(&dst))),
            "{src}: {stderr}"
        );
    }
    assert_eq!(fs::read(&dst).expect("read"), before);
    assert!(!cli_log(&env).contains("send: Unlock"), "no password was asked for");
    drop(daemon);
}

#[test]
fn merge_src_without_encryption_or_with_a_plaintext_header() {
    let env = Env::new();
    let dst = make(&env, "dst.7z", DST_PW, vec![file("a.txt", b"alpha")]);
    foreign(&env, "plain.7z", None, false, &[("plain.txt", b"plain")]);
    foreign(&env, "blocks.7z", Some((SRC_PW, 19)), false, &[("aes.txt", b"aes")]);
    let daemon = env.start_daemon();

    // Nothing in SRC is encrypted: the only password read is DST's.
    let stdout = merge_ok(&env, "plain.7z", "dst.7z", &format!("{DST_PW}\n"));
    assert!(stdout.contains("added 1"), "{stdout}");

    // A plaintext header over AES blocks: the password is checked on a block, so a wrong one is
    // refused and never cached.
    let out = merge(&env, "blocks.7z", "dst.7z", "not-the-password\n");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("wrong password"), "{}", text(&out.stderr));
    let status = text(&env.lokr(&["status"], "").stdout);
    assert!(!status.contains("blocks.7z"), "{status}");

    merge_ok(&env, "blocks.7z", "dst.7z", &format!("{SRC_PW}\n"));
    assert_eq!(
        archived(&dst, DST_PW),
        expected(&[("a.txt", b"alpha"), ("aes.txt", b"aes"), ("plain.txt", b"plain")])
    );
    drop(daemon);
}

#[test]
fn stale_merge_staging_is_cleared_at_startup() {
    let env = Env::new();
    let stale = staging_root(&env).join("999-0");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&stale)
        .expect("mkdir stale");
    fs::set_permissions(env.root().join("run/lokr"), fs::Permissions::from_mode(0o700)).expect("chmod");
    fs::write(stale.join("1"), b"plaintext from a killed merge").expect("write stale");
    let daemon = env.start_daemon();

    assert!(!stale.exists(), "stale staging removed");
    assert_staging_empty(&env);
    drop(daemon);
}
