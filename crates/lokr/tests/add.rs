//! Phase 4 end to end: `lokr add` against a real `lokr-daemon`. The race and uncertain-publish
//! tests drive the daemon's `test-seams` hooks (compiled in only through this package's
//! dev-dependency) with a script that runs at the named point. Every daemon is reaped on drop.

mod common;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::{Daemon, Env, added_names, corpus, counts_line, text};
use lokr_core::collision::{SuffixForm, conflict_name};
use lokr_core::digest::Sha256Digest;
use lokr_core::engine::{self, ArchiveKey, EntryKind};
use lokr_core::names;
use lokr_core::testdata::{self, Model};

const PASSWORD: &str = "Harbor-Lantern-5521-add";
const SEAM_HOOK_ENV: &str = "LOKR_TEST_SEAM_HOOK";

fn stdin() -> String {
    format!("{PASSWORD}\n")
}

/// A new archive's password, then its confirmation line.
fn new_archive() -> String {
    format!("{PASSWORD}\n{PASSWORD}\n")
}

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, bytes).expect("write");
}

/// Every entry of `archive`: its kind and, for a file, the SHA-256 of its content.
fn archived(archive: &Path) -> BTreeMap<String, (EntryKind, Option<Sha256Digest>)> {
    let key = ArchiveKey::new(PASSWORD).expect("key");
    let mut open = engine::open(archive, &key).expect("open archive");
    let entries = open.entries();
    let names = entries.iter().map(|e| e.name.clone()).collect();
    let digests = open.hash_entries(&names).expect("hash entries").digests;
    entries
        .into_iter()
        .map(|e| {
            let digest = digests.get(&e.name).copied();
            (e.name, (e.kind, digest))
        })
        .collect()
}

fn holds(archive: &Path, name: &str, bytes: &[u8]) -> bool {
    archived(archive).get(name).and_then(|(_, digest)| *digest) == Some(Sha256Digest::of(bytes))
}

/// lokr temp and delete-staging files (or a lock sidecar) left anywhere under `dir`.
fn leftovers(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).expect("read_dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() && !path.is_symlink() {
            found.extend(leftovers(&path));
        } else if names::is_lokr_internal(&path) {
            found.push(path);
        }
    }
    found
}

/// A daemon whose seam script runs `body` (sh) with `$1` the seam point and `$2`, `$3` its paths.
fn daemon_with_seam(env: &Env, body: &str) -> Daemon {
    let script = env.root().join("seam.sh");
    fs::write(&script, format!("#!/bin/sh\nset -e\n{body}\n")).expect("write seam");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod seam");
    env.start_daemon_with(&[(SEAM_HOOK_ENV, script.as_os_str())])
}

fn sh_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

#[test]
fn add_removes_sources_after_verify() {
    let env = Env::new();
    let work = env.work();
    write(&work.join("docs/a.txt"), b"alpha");
    write(&work.join("docs/sub/b.txt"), b"bravo");
    write(&work.join("docs/sub/empty.dat"), b"");
    fs::create_dir_all(work.join("docs/hollow/deeper")).expect("mkdir");
    write(&work.join("c.txt"), b"charlie");
    write(&work.join("x.log"), b"x-ray");
    write(&work.join("y.log"), b"yankee");
    let daemon = env.start_daemon();

    let out = env.lokr(
        &["--password-stdin", "add", "box.7z", "docs", "c.txt", "*.log"],
        &new_archive(),
    );
    assert!(out.status.success(), "add: {}", text(&out.stderr));
    let archive = work.join("box.7z");
    assert_eq!(
        text(&out.stdout),
        format!(
            "{}: added 10, replaced 0, unchanged 0\n  docs\n  docs/a.txt\n  docs/hollow\n  docs/hollow/deeper\n  docs/sub\n  docs/sub/b.txt\n  docs/sub/empty.dat\n  c.txt\n  x.log\n  y.log\n",
            env.shown(&archive)
        )
    );

    let entries = archived(&archive);
    let file = |bytes: &[u8]| (EntryKind::File, Some(Sha256Digest::of(bytes)));
    let dir = (EntryKind::Dir, None);
    let expected: BTreeMap<String, (EntryKind, Option<Sha256Digest>)> = [
        ("c.txt", file(b"charlie")),
        ("docs", dir),
        ("docs/a.txt", file(b"alpha")),
        ("docs/hollow", dir),
        ("docs/hollow/deeper", dir),
        ("docs/sub", dir),
        ("docs/sub/b.txt", file(b"bravo")),
        (
            "docs/sub/empty.dat",
            (EntryKind::EmptyFile, Some(Sha256Digest::empty())),
        ),
        ("x.log", file(b"x-ray")),
        ("y.log", file(b"yankee")),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_string(), value))
    .collect();
    assert_eq!(entries, expected);

    // Every source is gone, the directory argument went bottom-up, nothing staged is left.
    let mut remaining: Vec<String> = fs::read_dir(&work)
        .expect("read work")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    remaining.sort();
    assert_eq!(remaining, vec!["box.7z"]);
    assert!(leftovers(&env.root()).is_empty());
    drop(daemon);
}

/// Every name in `dir`, sorted.
fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read_dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// G9: the lock lives in the runtime dir, so add, checkout, checkin, rm and merge leave nothing
/// beside the archive but the archive.
#[test]
fn add_leaves_only_the_archive_in_its_dir() {
    let env = Env::new();
    let work = env.work();
    let vault = work.join("vault");
    fs::create_dir_all(&vault).expect("mkdir vault");
    write(&work.join("a.txt"), b"alpha");
    write(&work.join("b.txt"), b"bravo");
    write(&work.join("c.txt"), b"charlie");
    let daemon = env.start_daemon();
    let lokr_ok = |args: &[&str], stdin: &str| {
        let mut all = vec!["--password-stdin"];
        all.extend_from_slice(args);
        let out = env.lokr(&all, stdin);
        assert!(out.status.success(), "lokr {args:?}: {}", text(&out.stderr));
        text(&out.stdout)
    };
    let only_the_archive = |step: &str| assert_eq!(listing(&vault), vec!["box.7z"], "after {step}");

    lokr_ok(&["add", "vault/box.7z", "a.txt", "b.txt"], &new_archive());
    only_the_archive("add");

    let dir = PathBuf::from(lokr_ok(&["checkout", "vault/box.7z"], &stdin()).trim());
    fs::write(dir.join("a.txt"), b"alpha, edited").expect("edit");
    let id = dir.file_name().expect("id").to_string_lossy().into_owned();
    only_the_archive("checkout");
    lokr_ok(&["checkin", &id], &stdin());
    assert!(!dir.exists(), "checkin leaves {} behind", dir.display());
    only_the_archive("checkin");

    lokr_ok(&["rm", "vault/box.7z", "b.txt"], &stdin());
    only_the_archive("rm");

    lokr_ok(&["add", "src.7z", "c.txt"], &new_archive());
    lokr_ok(
        &["merge", "src.7z", "vault/box.7z"],
        &format!("{PASSWORD}\n{PASSWORD}\n"),
    );
    only_the_archive("merge");

    let archive = vault.join("box.7z");
    assert!(holds(&archive, "a.txt", b"alpha, edited"));
    assert!(holds(&archive, "c.txt", b"charlie"));
    assert!(!archived(&archive).contains_key("b.txt"));
    let locks = listing(&env.root().join("run/lokr/locks"));
    assert!(!locks.is_empty(), "the locks are in the runtime dir");
    assert!(
        locks
            .iter()
            .all(|name| name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())),
        "{locks:?}"
    );
    drop(daemon);
}

#[test]
fn add_glob_with_no_match_writes_nothing() {
    let env = Env::new();
    let work = env.work();
    write(&work.join("a.txt"), b"alpha");
    let daemon = env.start_daemon();
    let out = env.lokr(&["--password-stdin", "add", "box.7z", "a.txt", "*.pdf"], &new_archive());
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("no match for *.pdf"),
        "{}",
        text(&out.stderr)
    );
    assert!(work.join("a.txt").exists());
    assert!(!work.join("box.7z").exists());
    drop(daemon);
}

#[test]
fn add_keeps_source_changed_during_write() {
    let env = Env::new();
    let work = env.work();
    let a = work.join("a.txt");
    let b = work.join("b.txt");
    write(&a, b"alpha");
    write(&b, b"bravo");
    // After the archive is built and verified, before it is renamed into place: a.txt is edited
    // in place, as by a program still writing to it.
    let daemon = daemon_with_seam(
        &env,
        &format!(
            r#"if [ "$1" = before-rename ]; then printf ' edited' >> {}; fi"#,
            sh_quote(&a)
        ),
    );

    let out = env.lokr(&["--password-stdin", "add", "box.7z", "a.txt", "b.txt"], &new_archive());
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(err.contains("1 sources archived but not deleted"), "{err}");
    assert!(err.contains(&env.shown(&a)), "{err}");
    assert!(err.contains("changed after it was archived"), "{err}");
    assert!(!err.contains(&env.shown(&b)), "{err}");

    let archive = work.join("box.7z");
    assert!(holds(&archive, "a.txt", b"alpha"));
    assert!(holds(&archive, "b.txt", b"bravo"));
    assert_eq!(fs::read(&a).expect("a.txt kept"), b"alpha edited");
    assert!(!b.exists(), "the unchanged source is still deleted");
    assert!(leftovers(&env.root()).is_empty());
    drop(daemon);
}

#[test]
fn add_keeps_source_replaced_before_unlink() {
    let env = Env::new();
    let work = env.work();
    let a = work.join("a.txt");
    let b = work.join("b.txt");
    write(&a, b"alpha");
    write(&b, b"bravo");
    // An editor's atomic replace (write a temp, rename it onto the name):
    // - a.txt is replaced before lokr renames it to its delete name, so lokr stages the new file,
    //   finds it does not match, and renames it back;
    // - b.txt is replaced after lokr renamed it away, so the new file lands on the original name,
    //   untouched, and only the archived copy under the delete name is unlinked.
    let daemon = daemon_with_seam(
        &env,
        &format!(
            r#"replace() {{ printf "$2" > "$1.editor-tmp"; mv "$1.editor-tmp" "$1"; }}
if [ "$1" = before-stage ] && [ "$2" = {a} ]; then replace {a} 'alpha v2'; fi
if [ "$1" = after-stage ] && [ "$2" = {b} ]; then replace {b} 'bravo v2'; fi"#,
            a = sh_quote(&a),
            b = sh_quote(&b),
        ),
    );

    let out = env.lokr(&["--password-stdin", "add", "box.7z", "a.txt", "b.txt"], &new_archive());
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(
        err.contains(&format!("  {}: changed after it was archived", env.shown(&a))),
        "{err}"
    );
    assert!(!err.contains(&env.shown(&b)), "{err}");

    let archive = work.join("box.7z");
    assert!(holds(&archive, "a.txt", b"alpha"));
    assert!(holds(&archive, "b.txt", b"bravo"));
    assert_eq!(fs::read(&a).expect("a.txt kept"), b"alpha v2");
    assert_eq!(fs::read(&b).expect("b.txt replacement kept"), b"bravo v2");
    assert!(leftovers(&env.root()).is_empty());
    drop(daemon);
}

#[test]
fn add_leaves_changed_source_under_delete_name_when_name_taken() {
    let env = Env::new();
    let work = env.work();
    let a = work.join("a.txt");
    write(&a, b"alpha");
    // After the rename to the delete name: the staged file is written through (a writer that
    // held it open) and an editor creates a new a.txt, so the original name is taken.
    let daemon = daemon_with_seam(
        &env,
        r#"if [ "$1" = after-stage ]; then printf ' appended' >> "$3"; printf 'new' > "$2"; fi"#,
    );

    let out = env.lokr(&["--password-stdin", "add", "box.7z", "a.txt"], &new_archive());
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let staged = names::delete_staging_path_for_pid(&a, daemon_pid(&env));
    let err = text(&out.stderr);
    assert!(
        err.contains(&format!("{} (now at {})", env.shown(&a), env.shown(&staged))),
        "{err}"
    );
    assert!(err.contains("left under its delete name"), "{err}");
    assert_eq!(fs::read(&staged).expect("staged kept"), b"alpha appended");
    assert_eq!(fs::read(&a).expect("editor's file"), b"new");
    assert!(holds(&work.join("box.7z"), "a.txt", b"alpha"));
    drop(daemon);
}

/// The pid in the daemon's delete names: the one `lokr-daemon` process of this env.
fn daemon_pid(env: &Env) -> u32 {
    let staged: Vec<PathBuf> = leftovers(&env.work());
    let name = staged
        .first()
        .and_then(|p| p.file_name())
        .and_then(OsStr::to_str)
        .expect("a staged file")
        .to_string();
    name.rsplit('-').next().expect("pid").parse().expect("numeric pid")
}

#[test]
fn add_keeps_sources_when_publish_uncertain() {
    let env = Env::new();
    let work = env.work();
    write(&work.join("docs/a.txt"), b"alpha");
    write(&work.join("b.txt"), b"bravo");
    // The archive is renamed into place, then the directory fsync "fails".
    let daemon = daemon_with_seam(&env, r#"if [ "$1" = after-rename ]; then exit 1; fi"#);

    let out = env.lokr(&["--password-stdin", "add", "box.7z", "docs", "b.txt"], &new_archive());
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("archive written, durability not confirmed"), "{err}");
    assert!(err.contains("kept every source"), "{err}");

    assert!(holds(&work.join("box.7z"), "docs/a.txt", b"alpha"));
    assert_eq!(fs::read(work.join("docs/a.txt")).expect("kept"), b"alpha");
    assert_eq!(fs::read(work.join("b.txt")).expect("kept"), b"bravo");
    assert!(leftovers(&env.root()).is_empty());
    drop(daemon);
}

/// Audit round 3 finding 5: an archive under `$XDG_RUNTIME_DIR/lokr/` (here the merge staging root,
/// which the daemon clears at startup) is refused before anything is written; the source is kept.
#[test]
fn add_refuses_an_archive_under_the_runtime_dir() {
    let env = Env::new();
    let work = env.work();
    write(&work.join("statement.pdf"), b"%PDF");
    let daemon = env.start_daemon();
    let archive = env.root().join("run/lokr/merge/saved.7z");
    let archive_arg = archive.display().to_string();

    let out = env.lokr(
        &["--password-stdin", "add", &archive_arg, "statement.pdf"],
        &new_archive(),
    );
    assert_eq!(out.status.code(), Some(1), "stdout: {}", text(&out.stdout));
    let err = text(&out.stderr);
    assert!(err.contains("is under lokr's runtime dir"), "{err}");
    assert!(!archive.exists());
    assert_eq!(fs::read(work.join("statement.pdf")).expect("kept"), b"%PDF");
    drop(daemon);
}

/// Audit round 3 finding 2: after a `PublishedUncertain` add, the identical retry finds every item
/// unchanged and writes nothing. While the archive's fsync keeps failing, the retry keeps every
/// source and exits 1; once the fsync succeeds, the retry deletes them.
#[test]
fn add_retry_after_uncertain_publish_deletes_only_after_fsync() {
    let env = Env::new();
    let work = env.work();
    write(&work.join("docs/a.txt"), b"alpha");
    write(&work.join("b.txt"), b"bravo");
    let failing = env.root().join("fsync-fails");
    write(&failing, b"");
    let daemon = daemon_with_seam(
        &env,
        &format!(
            r#"case "$1" in after-rename|unchanged-sync) if [ -e {} ]; then exit 1; fi ;; esac"#,
            sh_quote(&failing)
        ),
    );
    let args = ["--password-stdin", "add", "box.7z", "docs", "b.txt"];
    let assert_kept = |out: &std::process::Output| {
        assert_eq!(out.status.code(), Some(1), "stdout: {}", text(&out.stdout));
        let err = text(&out.stderr);
        assert!(err.contains("durability not confirmed"), "{err}");
        assert!(err.contains("kept every source"), "{err}");
        assert_eq!(fs::read(work.join("docs/a.txt")).expect("kept"), b"alpha");
        assert_eq!(fs::read(work.join("b.txt")).expect("kept"), b"bravo");
    };

    assert_kept(&env.lokr(&args, &new_archive()));
    // The identical retry: nothing to write, and the fsync still fails.
    assert_kept(&env.lokr(&args, &new_archive()));

    fs::remove_file(&failing).expect("clear the fsync failure");
    let out = env.lokr(&args, &new_archive());
    assert!(out.status.success(), "retry: {}", text(&out.stderr));
    assert!(
        text(&out.stdout).ends_with("added 0, replaced 0, unchanged 3\n"),
        "{}",
        text(&out.stdout)
    );
    assert!(!work.join("docs").exists());
    assert!(!work.join("b.txt").exists());
    assert!(holds(&work.join("box.7z"), "docs/a.txt", b"alpha"));
    assert!(leftovers(&env.root()).is_empty());
    drop(daemon);
}

/// Audit round 3, probe P-A: archive the file `a`, then the directory `a` holding `b`. The second
/// add would make an archive no checkout can extract (file `a` and file `a/b`); it is refused with
/// its source kept, and the archive still checks out. (A file is named by its file name, so `a/b`
/// given alone is now the entry `b`; the directory is how the clash is reached.)
#[test]
fn add_refuses_an_entry_under_an_archived_file() {
    let env = Env::new();
    let work = env.work();
    let daemon = env.start_daemon();

    write(&work.join("a"), b"one\n");
    let out = env.lokr(&["--password-stdin", "add", "box.7z", "a"], &new_archive());
    assert!(out.status.success(), "first add: {}", text(&out.stderr));
    assert!(!work.join("a").exists());

    write(&work.join("a/b"), b"two\n");
    let out = env.lokr(&["--password-stdin", "add", "box.7z", "a"], &new_archive());
    assert_eq!(out.status.code(), Some(1), "stdout: {}", text(&out.stdout));
    let err = text(&out.stderr);
    assert!(
        err.contains(r#"directory entry "a" would land on a file of the same name; add with --replace"#),
        "{err}"
    );
    assert_eq!(fs::read(work.join("a/b")).expect("source kept"), b"two\n");

    let archive = work.join("box.7z");
    assert_eq!(archived(&archive).keys().collect::<Vec<_>>(), ["a"]);
    let out = env.lokr(&["--password-stdin", "checkout", "box.7z", "--for", "5m"], &stdin());
    assert!(out.status.success(), "checkout: {}", text(&out.stderr));
    let dir = PathBuf::from(text(&out.stdout).trim());
    assert_eq!(fs::read(dir.join("a")).expect("checked-out a"), b"one\n");
    drop(daemon);
}

#[test]
fn add_same_content_twice_has_one_entry() {
    let env = Env::new();
    let work = env.work();
    let a = work.join("a.txt");
    let daemon = env.start_daemon();

    write(&a, b"alpha");
    let out = env.lokr(&["--password-stdin", "add", "box.7z", "a.txt"], &new_archive());
    assert!(out.status.success(), "first add: {}", text(&out.stderr));
    let archive = work.join("box.7z");
    let first = fs::read(&archive).expect("archive");

    write(&a, b"alpha");
    let out = env.lokr(&["--password-stdin", "add", "box.7z", "a.txt"], &new_archive());
    assert!(out.status.success(), "second add: {}", text(&out.stderr));
    assert!(
        text(&out.stdout).ends_with("added 0, replaced 0, unchanged 1\n"),
        "{}",
        text(&out.stdout)
    );

    let entries = archived(&archive);
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert!(holds(&archive, "a.txt", b"alpha"));
    assert_eq!(fs::read(&archive).expect("archive"), first, "nothing was rewritten");
    assert!(!a.exists(), "a source the archive already holds is deleted");
    drop(daemon);
}

/// `--replace` restores the replace rule: different bytes under one name replace the entry,
/// regardless of mtime, and a replaced entry is counted, not listed.
#[test]
fn replace_flag_replaces() {
    let env = Env::new();
    let work = env.work();
    let a = work.join("a.txt");
    let daemon = env.start_daemon();

    write(&a, b"newer content");
    let out = env.lokr(&["--password-stdin", "add", "box.7z", "a.txt"], &new_archive());
    assert!(out.status.success(), "first add: {}", text(&out.stderr));

    write(&a, b"older content");
    let year_ago = SystemTime::now() - Duration::from_secs(365 * 24 * 3600);
    fs::File::options()
        .write(true)
        .open(&a)
        .expect("open")
        .set_modified(year_ago)
        .expect("set mtime");
    let out = env.lokr(
        &["--password-stdin", "add", "--replace", "box.7z", "a.txt"],
        &new_archive(),
    );
    assert!(out.status.success(), "second add: {}", text(&out.stderr));
    let archive = work.join("box.7z");
    assert_eq!(
        text(&out.stdout),
        format!("{}: added 0, replaced 1, unchanged 0\n", env.shown(&archive))
    );

    assert_eq!(archived(&archive).len(), 1);
    assert!(holds(&archive, "a.txt", b"older content"));
    assert!(!a.exists());
    drop(daemon);
}

#[test]
fn add_rejects_symlinks_and_root() {
    let env = Env::new();
    let work = env.work();
    let a = work.join("a.txt");
    write(&a, b"alpha");
    std::os::unix::fs::symlink(&a, work.join("link.txt")).expect("symlink");
    write(&work.join("docs/b.txt"), b"bravo");
    std::os::unix::fs::symlink(&a, work.join("docs/inner-link.txt")).expect("symlink");
    let daemon = env.start_daemon();

    for (args, says) in [
        (vec!["/"], "/ has no name to store it under"),
        (vec!["a.txt", "link.txt"], "link.txt is a symlink"),
        (vec!["docs"], "inner-link.txt is a symlink"),
    ] {
        let mut argv = vec!["--password-stdin", "add", "box.7z"];
        argv.extend(&args);
        // No password on stdin: the daemon refuses the paths before it ever asks for one.
        let out = env.lokr(&argv, "");
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let err = text(&out.stderr);
        assert!(err.contains(says), "{args:?}: {err}");
    }
    // Refused before any password was asked for and before anything was written or deleted.
    assert!(!work.join("box.7z").exists());
    assert_eq!(fs::read(&a).expect("a.txt"), b"alpha");
    assert_eq!(fs::read(work.join("docs/b.txt")).expect("b.txt"), b"bravo");
    assert!(fs::symlink_metadata(work.join("link.txt")).expect("link").is_symlink());
    drop(daemon);
}

#[test]
fn add_rejects_archive_internal_and_runtime_paths() {
    let env = Env::new();
    let work = env.work();
    write(&work.join("a.txt"), b"alpha");
    let daemon = env.start_daemon();
    let out = env.lokr(&["--password-stdin", "add", "box.7z", "a.txt"], &new_archive());
    assert!(out.status.success(), "{}", text(&out.stderr));
    let archive = work.join("box.7z");
    let before = fs::read(&archive).expect("archive");

    write(&work.join("b.txt"), b"bravo");
    // The cwd as a directory argument: its sorted walk reaches the archive first.
    let out = env.lokr(&["--password-stdin", "add", "box.7z", "."], &new_archive());
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("box.7z is the archive itself"),
        "{}",
        text(&out.stderr)
    );

    write(&work.join(".c.txt.lokr-del-12345"), b"staged");
    // A legacy lock sidecar: locks live in the runtime dir now, but an earlier build left one.
    write(&work.join("box.7z.lokr-lock"), b"");
    let runtime_file = env.root().join("run/lokr/stray.txt");
    write(&runtime_file, b"plaintext");
    let runtime_arg = runtime_file.display().to_string();
    for (args, says) in [
        (vec!["b.txt", "box.7z"], "is the archive itself"),
        (vec!["box.7z.lokr-lock"], "a legacy .lokr-lock sidecar"),
        (vec![".c.txt.lokr-del-12345"], "a delete staging file; lokr owns it"),
        (vec![runtime_arg.as_str()], "is under lokr's runtime dir"),
    ] {
        let mut argv = vec!["--password-stdin", "add", "box.7z"];
        argv.extend(&args);
        let out = env.lokr(&argv, &new_archive());
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let err = text(&out.stderr);
        assert!(err.contains(says), "{args:?}: {err}");
    }
    assert_eq!(fs::read(&archive).expect("archive"), before);
    assert!(work.join("b.txt").exists() && runtime_file.exists());
    drop(daemon);
}

/// `lokr` run from `cwd` instead of the env's work dir.
fn lokr_in(env: &Env, cwd: &Path, args: &[&str], stdin: &str) -> std::process::Output {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = env
        .command(env!("CARGO_BIN_EXE_lokr"))
        .current_dir(cwd)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn lokr");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("wait lokr")
}

/// G1: a file is stored as its file name, however it is spelled: an absolute path from outside
/// the cwd, an absolute path under it, an absolute glob, a nested relative path.
#[test]
fn absolute_file_is_stored_by_its_file_name() {
    let env = Env::new();
    let work = env.work();
    let outside = env.root().join("src/sub/x.jpg");
    write(&outside, b"x-ray");
    let under = work.join("docs/a.pdf");
    write(&under, b"alpha");
    write(&work.join("docs/b.log"), b"bravo");
    write(&work.join("deep/er/c.txt"), b"charlie");
    let daemon = env.start_daemon();

    let outside_arg = outside.display().to_string();
    let under_arg = under.display().to_string();
    let glob = format!("{}/docs/*.log", work.display());
    let out = env.lokr(
        &[
            "--password-stdin",
            "add",
            "box.7z",
            &outside_arg,
            &under_arg,
            &glob,
            "deep/er/c.txt",
        ],
        &new_archive(),
    );
    assert!(out.status.success(), "add: {}", text(&out.stderr));
    let archive = work.join("box.7z");
    assert_eq!(
        text(&out.stdout),
        format!(
            "{}: added 4, replaced 0, unchanged 0\n  x.jpg\n  a.pdf\n  b.log\n  c.txt\n",
            env.shown(&archive)
        )
    );
    assert_eq!(
        archived(&archive).into_keys().collect::<Vec<_>>(),
        ["a.pdf", "b.log", "c.txt", "x.jpg"]
    );
    assert!(holds(&archive, "x.jpg", b"x-ray"));
    assert!(!outside.exists() && !under.exists(), "the sources are deleted");
    drop(daemon);
}

/// G1: a directory keeps its own name, spelled absolute, with a trailing slash, or as `.`.
#[test]
fn directory_keeps_its_own_name() {
    let env = Env::new();
    let work = env.work();
    let trip = env.root().join("pictures/trip");
    write(&trip.join("IMG_0001.jpg"), b"one");
    write(&trip.join("sub/x.jpg"), b"x");
    write(&work.join("docs/a.txt"), b"alpha");
    write(&work.join("here/n.txt"), b"note");
    let daemon = env.start_daemon();

    let trip_arg = trip.display().to_string();
    let out = env.lokr(
        &["--password-stdin", "add", "box.7z", &trip_arg, "docs/"],
        &new_archive(),
    );
    assert!(out.status.success(), "add: {}", text(&out.stderr));
    let archive = work.join("box.7z");
    assert_eq!(
        added_names(&text(&out.stdout)),
        [
            "trip",
            "trip/IMG_0001.jpg",
            "trip/sub",
            "trip/sub/x.jpg",
            "docs",
            "docs/a.txt"
        ]
    );
    assert_eq!(
        archived(&archive).into_keys().collect::<Vec<_>>(),
        [
            "docs",
            "docs/a.txt",
            "trip",
            "trip/IMG_0001.jpg",
            "trip/sub",
            "trip/sub/x.jpg"
        ]
    );
    assert!(holds(&archive, "trip/sub/x.jpg", b"x"));
    assert!(!trip.exists(), "the directory argument is removed once empty");

    // `.` takes the cwd's own name; the cwd itself stays.
    let here = work.join("here");
    let out = lokr_in(
        &env,
        &here,
        &["--password-stdin", "add", "../dot.7z", "."],
        &new_archive(),
    );
    assert!(out.status.success(), "add .: {}", text(&out.stderr));
    assert_eq!(
        archived(&work.join("dot.7z")).into_keys().collect::<Vec<_>>(),
        ["here", "here/n.txt"]
    );
    assert!(here.is_dir() && !here.join("n.txt").exists());
    drop(daemon);
}

/// One add, two sources with one file name: refused, naming both, nothing written or deleted.
#[test]
fn same_name_from_two_dirs_in_one_add_is_refused() {
    let env = Env::new();
    let work = env.work();
    let a = work.join("a/notes.txt");
    let b = work.join("b/notes.txt");
    write(&a, b"first");
    write(&b, b"second");
    let daemon = env.start_daemon();

    // No password on stdin: the plan refuses before one is asked for.
    let out = env.lokr(&["--password-stdin", "add", "box.7z", "a/notes.txt", "b/notes.txt"], "");
    assert_eq!(out.status.code(), Some(1), "stdout: {}", text(&out.stdout));
    let err = text(&out.stderr);
    assert!(
        err.contains(&format!(
            "{} and {} would both be stored as \"notes.txt\"",
            env.shown(&a),
            env.shown(&b)
        )),
        "{err}"
    );
    assert!(!work.join("box.7z").exists());
    assert_eq!(fs::read(&a).expect("a kept"), b"first");
    assert_eq!(fs::read(&b).expect("b kept"), b"second");
    drop(daemon);
}

/// D1: two adds of one file name with different bytes keep both entries, each with its own bytes;
/// both sources are deleted and the output names the kept name.
#[test]
fn second_add_of_a_different_same_named_file_keeps_both() {
    let env = Env::new();
    let work = env.work();
    let a = work.join("a/notes.txt");
    let b = work.join("b/notes.txt");
    write(&a, b"first");
    write(&b, b"second");
    let daemon = env.start_daemon();
    let archive = work.join("box.7z");

    let out = env.lokr(&["--password-stdin", "add", "box.7z", "a/notes.txt"], &new_archive());
    assert!(out.status.success(), "first add: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!(
            "{}: added 1, replaced 0, unchanged 0\n  notes.txt\n",
            env.shown(&archive)
        )
    );

    let out = env.lokr(&["--password-stdin", "add", "box.7z", "b/notes.txt"], &new_archive());
    assert!(out.status.success(), "second add: {}", text(&out.stderr));
    let kept_as = conflict_name("notes.txt", &Sha256Digest::of(b"second"), SuffixForm::Short);
    assert!(
        kept_as.starts_with("notes.lokr-") && kept_as.ends_with(".txt"),
        "{kept_as}"
    );
    assert_eq!(
        text(&out.stdout),
        format!(
            "{}: added 1, replaced 0, unchanged 0\n  {kept_as}  (kept both: notes.txt already held different bytes)\n",
            env.shown(&archive)
        )
    );
    assert_eq!(archived(&archive).len(), 2);
    assert!(holds(&archive, "notes.txt", b"first"));
    assert!(holds(&archive, &kept_as, b"second"));
    assert!(!a.exists() && !b.exists(), "both sources are deleted");
    assert!(leftovers(&env.root()).is_empty());
    drop(daemon);
}

/// D1 length rule: the keep-both name of a 255-byte file name is cut to fit 255 bytes, and the
/// entry extracts.
#[test]
fn keep_both_name_of_a_255_byte_file_fits_255_bytes() {
    let env = Env::new();
    let work = env.work();
    let name = format!("{}.txt", "a".repeat(names::NAME_MAX - 4));
    assert_eq!(name.len(), names::NAME_MAX);
    write(&work.join("one").join(&name), b"first");
    write(&work.join("two").join(&name), b"second");
    let daemon = env.start_daemon();
    let archive = work.join("box.7z");

    for dir in ["one", "two"] {
        let arg = format!("{dir}/{name}");
        let out = env.lokr(&["--password-stdin", "add", "box.7z", &arg], &new_archive());
        assert!(out.status.success(), "add {dir}: {}", text(&out.stderr));
    }
    let entries: Vec<String> = archived(&archive).into_keys().collect();
    assert_eq!(entries.len(), 2, "{entries:?}");
    let kept_as = entries.iter().find(|e| **e != name).expect("the kept name");
    assert!(kept_as.len() <= names::NAME_MAX, "{} bytes", kept_as.len());
    assert!(
        kept_as.ends_with(&format!(".lokr-{}.txt", Sha256Digest::of(b"second").short_hex())),
        "{kept_as}"
    );
    assert!(holds(&archive, kept_as, b"second"));

    let out = env.lokr(&["--password-stdin", "checkout", "box.7z", "--for", "5m"], &stdin());
    assert!(out.status.success(), "checkout: {}", text(&out.stderr));
    let dir = PathBuf::from(text(&out.stdout).trim());
    assert_eq!(fs::read(dir.join(kept_as)).expect("the kept entry extracts"), b"second");
    assert_eq!(fs::read(dir.join(&name)).expect("the first entry extracts"), b"first");
    drop(daemon);
}

/// Panel round 2: a 255-byte file name (the ext4 limit) is added and its source deleted. The
/// delete staging name `.` + name + `.lokr-del-<pid>` would exceed the limit, so it is shortened.
/// The daemon starts at systemd's open-file limits (soft 1024, hard 524288), as installed.
#[test]
fn add_255_byte_name_deletes_the_source() {
    let env = Env::new();
    let work = env.work();
    let name = "a".repeat(names::NAME_MAX);
    let bytes = testdata::incompressible(&name, 70_000);
    write(&work.join(&name), &bytes);
    let daemon = env.start_daemon_with_nofile(1024, 524_288);

    let out = env.lokr(&["--password-stdin", "add", "long.7z", &name], &new_archive());
    assert!(out.status.success(), "add: {}{}", text(&out.stdout), text(&out.stderr));
    let archive = work.join("long.7z");
    assert_eq!(
        text(&out.stdout),
        format!("{}: added 1, replaced 0, unchanged 0\n  {name}\n", env.shown(&archive))
    );
    assert!(holds(&archive, &name, &bytes));
    assert!(!work.join(&name).exists(), "the source is deleted");
    assert!(leftovers(&env.root()).is_empty(), "{:?}", leftovers(&env.root()));
    drop(daemon);
}

/// Panel round 2: add holds every source open until the encode, and systemd starts the daemon
/// at a soft open-file limit of 1024. The daemon raises its soft limit to the hard one, so a
/// 2,000-file batch adds and deletes every source.
#[test]
fn add_2000_files_under_a_1024_fd_soft_limit() {
    let env = Env::new();
    let work = env.work();
    let mut model = Model::new();
    for i in 0..2000 {
        let name = format!("many/f{i:04}");
        let bytes = testdata::incompressible(&name, 100 + i % 300);
        model.file(name, bytes);
    }
    model.add_parent_dirs();
    corpus::write_to(&work, &model);
    let daemon = env.start_daemon_with_nofile(1024, 524_288);

    let out = env.lokr(&["--password-stdin", "add", "many.7z", "many"], &new_archive());
    assert!(out.status.success(), "add: {}{}", text(&out.stdout), text(&out.stderr));
    let archive = work.join("many.7z");
    let stdout = text(&out.stdout);
    assert_eq!(
        counts_line(&stdout),
        format!("{}: added 2001, replaced 0, unchanged 0", env.shown(&archive))
    );
    assert_eq!(added_names(&stdout).len(), 2001, "every name fits under the reply cap");
    corpus::assert_archive_eq(&archive, PASSWORD, &model);
    assert!(!work.join("many").exists(), "every source is deleted");
    let limits =
        fs::read_to_string(Path::new("/proc").join(daemon.pid().to_string()).join("limits")).expect("daemon limits");
    let open_files = limits
        .lines()
        .find(|line| line.starts_with("Max open files"))
        .expect("Max open files line");
    assert_eq!(
        open_files.split_whitespace().collect::<Vec<_>>(),
        ["Max", "open", "files", "524288", "524288", "files"],
        "the daemon raised its soft limit to the hard one"
    );
    drop(daemon);
}

/// E5: a new archive on stdin reads a second line and refuses a mismatch. Nothing is written and
/// the source stays.
#[test]
fn stdin_create_with_mismatched_confirmation_writes_nothing() {
    let env = Env::new();
    let daemon = env.start_daemon();
    write(&env.work().join("m.txt"), b"keep me");

    let out = env.lokr(&["--password-stdin", "add", "m.7z", "m.txt"], "a\nb\n");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains("passwords do not match"),
        "{}",
        text(&out.stderr)
    );
    assert!(env.work().join("m.txt").exists(), "the source must stay");
    assert!(!env.work().join("m.7z").exists(), "no archive may be written");
    drop(daemon);
}

#[test]
fn stdin_create_with_matching_confirmation_archives_and_deletes_the_source() {
    let env = Env::new();
    let daemon = env.start_daemon();
    write(&env.work().join("m.txt"), b"archive me");

    let out = env.lokr(&["--password-stdin", "add", "m.7z", "m.txt"], "a\na\n");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(!env.work().join("m.txt").exists(), "the source is deleted");
    assert!(env.work().join("m.7z").exists());
    drop(daemon);
}

/// Stdin ending after the first line of a create: refused, nothing written.
#[test]
fn stdin_create_without_a_confirmation_line_writes_nothing() {
    let env = Env::new();
    let daemon = env.start_daemon();
    write(&env.work().join("m.txt"), b"keep me");

    let out = env.lokr(&["--password-stdin", "add", "m.7z", "m.txt"], "a\n");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains("no confirmation line"),
        "{}",
        text(&out.stderr)
    );
    assert!(env.work().join("m.txt").exists());
    assert!(!env.work().join("m.7z").exists());
    drop(daemon);
}
