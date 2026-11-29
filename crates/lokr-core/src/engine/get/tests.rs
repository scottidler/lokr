#![allow(clippy::unwrap_used)]
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;

use super::*;
use crate::engine::{ClashRule, EntrySource, LockDir, NewEntry, WriteHooks, add};

const PW: &str = "get-test-password";

fn key() -> ArchiveKey {
    ArchiveKey::new(PW).unwrap()
}

fn file(name: &str, bytes: &[u8]) -> NewEntry {
    NewEntry::File {
        name: name.to_string(),
        source: EntrySource::Bytes(bytes.to_vec()),
    }
}

/// A scratch dir with an empty `out/`, and an archive built from `batches`, one block per batch.
fn archive_of(batches: Vec<Vec<NewEntry>>) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().canonicalize().unwrap();
    fs::create_dir(real.join("out")).unwrap();
    let archive = real.join("box.7z");
    for batch in batches {
        add(
            &archive,
            &key(),
            batch,
            ClashRule::Replace,
            &LockDir::new(&real),
            &WriteHooks::none(),
        )
        .unwrap();
    }
    let out = real.join("out");
    (dir, archive, out)
}

fn names(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|s| s.to_string()).collect()
}

fn pick(list: &'static [&'static str]) -> impl FnOnce(&[EntryInfo]) -> Result<BTreeSet<String>, EngineError> {
    move |_| Ok(names(list))
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

/// Every path under `dir`, relative, sorted.
fn tree(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if fs::symlink_metadata(&path).unwrap().is_dir() {
                stack.push(path.clone());
            }
            out.push(path.strip_prefix(dir).unwrap().display().to_string());
        }
    }
    out.sort();
    out
}

#[test]
fn get_writes_only_the_selected_entries_with_private_modes() {
    let (dir, archive, out) = archive_of(vec![vec![
        NewEntry::Dir { name: "hollow".into() },
        file("trip/sub/x.jpg", b"photo"),
        file("trip/empty", b""),
        file("other.txt", b"not asked for"),
    ]]);
    let report = get(
        &archive,
        &key(),
        &out,
        pick(&["hollow", "trip/empty", "trip/sub/x.jpg"]),
        &ExtractHooks::none(),
    )
    .unwrap();
    assert_eq!(report.written, names(&["hollow", "trip/empty", "trip/sub/x.jpg"]));
    assert_eq!((report.files, report.dirs), (2, 1));
    assert_eq!(
        tree(&out),
        ["hollow", "trip", "trip/empty", "trip/sub", "trip/sub/x.jpg"]
    );
    assert_eq!(fs::read(out.join("trip/sub/x.jpg")).unwrap(), b"photo");
    assert_eq!(fs::read(out.join("trip/empty")).unwrap(), b"");
    for file in ["trip/sub/x.jpg", "trip/empty"] {
        assert_eq!(mode(&out.join(file)), 0o600, "{file}");
    }
    for dir in ["hollow", "trip", "trip/sub"] {
        assert_eq!(mode(&out.join(dir)), 0o700, "{dir}");
    }
    drop(dir);
}

#[test]
fn get_one_entry_decodes_only_its_block() {
    let (dir, archive, out) = archive_of(vec![
        vec![file("a.txt", b"alpha"), file("a2.txt", b"alpha two")],
        vec![file("b.txt", b"bravo"), file("b2.txt", b"bravo two")],
        vec![file("c.txt", b"charlie")],
    ]);
    let report = get(&archive, &key(), &out, pick(&["b2.txt"]), &ExtractHooks::none()).unwrap();
    assert_eq!((report.blocks_decoded, report.blocks), (1, 3));
    assert_eq!(tree(&out), ["b2.txt"], "a drained neighbor is not written");
    assert_eq!(fs::read(out.join("b2.txt")).unwrap(), b"bravo two");
    drop(dir);
}

#[test]
fn an_empty_file_or_a_directory_decodes_no_block() {
    let (dir, archive, out) = archive_of(vec![vec![
        file("data.bin", b"data"),
        file("empty", b""),
        NewEntry::Dir { name: "d".into() },
    ]]);
    let report = get(&archive, &key(), &out, pick(&["d", "empty"]), &ExtractHooks::none()).unwrap();
    assert_eq!(report.blocks_decoded, 0);
    assert_eq!(tree(&out), ["d", "empty"]);
    drop(dir);
}

#[test]
fn an_existing_target_is_refused_before_anything_is_written() {
    let (dir, archive, out) = archive_of(vec![vec![file("a.txt", b"alpha"), file("b.txt", b"bravo")]]);
    fs::write(out.join("b.txt"), b"mine").unwrap();
    // A file created and removed again would still change the directory's mtime.
    let mtime = fs::metadata(&out).unwrap().modified().unwrap();
    let err = get(&archive, &key(), &out, pick(&["a.txt", "b.txt"]), &ExtractHooks::none()).unwrap_err();
    assert!(
        matches!(&err, EngineError::TargetExists { target } if *target == out.join("b.txt")),
        "{err}"
    );
    assert_eq!(tree(&out), ["b.txt"], "a.txt was written");
    assert_eq!(fs::read(out.join("b.txt")).unwrap(), b"mine");
    assert_eq!(
        fs::metadata(&out).unwrap().modified().unwrap(),
        mtime,
        "a.txt was written before the check refused"
    );

    // A dangling symlink is a target that exists.
    fs::remove_file(out.join("b.txt")).unwrap();
    symlink("/nonexistent/lokr", out.join("b.txt")).unwrap();
    let err = get(&archive, &key(), &out, pick(&["b.txt"]), &ExtractHooks::none()).unwrap_err();
    assert!(matches!(err, EngineError::TargetExists { .. }), "{err}");
    drop(dir);
}

#[test]
fn a_file_or_a_symlink_in_a_parent_s_way_is_refused() {
    let (dir, archive, out) = archive_of(vec![vec![file("trip/x.jpg", b"photo"), file("a.txt", b"alpha")]]);
    fs::write(out.join("trip"), b"a file").unwrap();
    let err = get(
        &archive,
        &key(),
        &out,
        pick(&["a.txt", "trip/x.jpg"]),
        &ExtractHooks::none(),
    )
    .unwrap_err();
    assert!(
        matches!(&err, EngineError::TargetBlocked { path, .. } if *path == out.join("trip")),
        "{err}"
    );
    assert_eq!(tree(&out), ["trip"]);

    // A symlink to a real directory is in the way too: nothing lands behind it.
    let elsewhere = dir.path().canonicalize().unwrap().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::remove_file(out.join("trip")).unwrap();
    symlink(&elsewhere, out.join("trip")).unwrap();
    let err = get(&archive, &key(), &out, pick(&["trip/x.jpg"]), &ExtractHooks::none()).unwrap_err();
    assert!(matches!(err, EngineError::TargetBlocked { .. }), "{err}");
    assert_eq!(tree(&elsewhere), Vec::<String>::new());
    drop(dir);
}

#[test]
fn an_existing_parent_directory_is_written_into() {
    let (dir, archive, out) = archive_of(vec![vec![file("trip/x.jpg", b"photo")]]);
    fs::create_dir(out.join("trip")).unwrap();
    fs::write(out.join("trip/keep.txt"), b"mine").unwrap();
    get(&archive, &key(), &out, pick(&["trip/x.jpg"]), &ExtractHooks::none()).unwrap();
    assert_eq!(tree(&out), ["trip", "trip/keep.txt", "trip/x.jpg"]);
    drop(dir);
}

#[test]
fn a_target_taken_after_the_check_is_never_overwritten_and_the_get_is_undone() {
    let (dir, archive, out) = archive_of(vec![vec![file("d/a.txt", b"alpha"), file("d/b.txt", b"bravo")]]);
    let theirs = out.join("d/b.txt");
    let hooks = ExtractHooks {
        after_entry: Some(Box::new(move |path| {
            if path.ends_with("a.txt") {
                fs::write(&theirs, b"theirs")?;
            }
            Ok(())
        })),
    };
    let err = get(&archive, &key(), &out, pick(&["d/a.txt", "d/b.txt"]), &hooks).unwrap_err();
    assert!(matches!(err, EngineError::TargetExists { .. }), "{err}");
    assert_eq!(fs::read(out.join("d/b.txt")).unwrap(), b"theirs");
    assert_eq!(
        tree(&out),
        ["d", "d/b.txt"],
        "a.txt is removed; d holds theirs, so it stays"
    );
    drop(dir);
}

#[test]
fn a_symlink_swapped_in_after_the_check_redirects_nothing() {
    let (dir, archive, out) = archive_of(vec![vec![file("d/a.txt", b"alpha"), file("d/b.txt", b"bravo")]]);
    let elsewhere = dir.path().canonicalize().unwrap().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let (d, moved, target) = (out.join("d"), out.join("d-moved"), elsewhere.clone());
    let hooks = ExtractHooks {
        after_entry: Some(Box::new(move |path| {
            if path.ends_with("a.txt") {
                fs::rename(&d, &moved)?;
                symlink(&target, &d)?;
            }
            Ok(())
        })),
    };
    let err = get(&archive, &key(), &out, pick(&["d/a.txt", "d/b.txt"]), &hooks).unwrap_err();
    assert!(matches!(err, EngineError::Io { .. }), "{err}");
    assert_eq!(tree(&elsewhere), Vec::<String>::new(), "a write followed the symlink");
    drop(dir);
}

#[test]
fn a_failed_write_removes_what_the_get_created() {
    let (dir, archive, out) = archive_of(vec![vec![
        NewEntry::Dir { name: "hollow".into() },
        file("t/a.txt", b"alpha"),
        file("t/b.txt", b"bravo"),
    ]]);
    let hooks = ExtractHooks {
        after_entry: Some(Box::new(|path| {
            if path.ends_with("b.txt") {
                return Err(io::Error::other("No space left on device"));
            }
            Ok(())
        })),
    };
    let err = get(&archive, &key(), &out, pick(&["hollow", "t/a.txt", "t/b.txt"]), &hooks).unwrap_err();
    assert!(err.to_string().contains("No space left on device"), "{err}");
    assert_eq!(tree(&out), Vec::<String>::new());
    drop(dir);
}

#[test]
fn selector_refusal_empty_selection_and_unknown_names_write_nothing() {
    let (dir, archive, out) = archive_of(vec![vec![file("a.txt", b"alpha")]]);
    #[derive(Debug)]
    enum Refused {
        Selector,
        Engine(#[allow(dead_code)] EngineError),
    }
    impl From<EngineError> for Refused {
        fn from(e: EngineError) -> Self {
            Refused::Engine(e)
        }
    }
    let err = get(
        &archive,
        &key(),
        &out,
        |_| Err(Refused::Selector),
        &ExtractHooks::none(),
    )
    .unwrap_err();
    assert!(matches!(err, Refused::Selector), "{err:?}");

    let err = get(&archive, &key(), &out, pick(&[]), &ExtractHooks::none()).unwrap_err();
    assert!(
        matches!(
            err,
            EngineError::InvalidSpec {
                problem: SpecProblem::NothingSelected,
                ..
            }
        ),
        "{err}"
    );
    let err = get(&archive, &key(), &out, pick(&["nope"]), &ExtractHooks::none()).unwrap_err();
    assert!(
        matches!(
            &err,
            EngineError::InvalidSpec {
                problem: SpecProblem::NotInArchive(name),
                ..
            } if name == "nope"
        ),
        "{err}"
    );
    assert_eq!(tree(&out), Vec::<String>::new());
    drop(dir);
}

#[test]
fn get_with_a_wrong_password_is_typed() {
    let (dir, archive, out) = archive_of(vec![vec![file("a.txt", b"alpha")]]);
    let err = get(
        &archive,
        &ArchiveKey::new("nope").unwrap(),
        &out,
        pick(&["a.txt"]),
        &ExtractHooks::none(),
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::WrongPassword { .. }), "{err}");
    drop(dir);
}

/// Implementation audit round 1, W1: an output saved over (an editor's atomic save) before a later
/// entry fails is the user's file now; the rollback leaves it and removes only what is still its
/// own.
#[test]
fn a_rollback_leaves_an_output_replaced_since_the_get_created_it() {
    let (dir, archive, out) = archive_of(vec![vec![file("t/a.txt", b"alpha"), file("t/b.txt", b"bravo")]]);
    let (a, swap) = (out.join("t/a.txt"), out.join("t/.a.txt.swp"));
    let hooks = ExtractHooks {
        after_entry: Some(Box::new(move |path| {
            if path.ends_with("b.txt") {
                fs::write(&swap, b"saved by the user")?;
                fs::rename(&swap, &a)?;
                return Err(io::Error::other("No space left on device"));
            }
            Ok(())
        })),
    };
    let err = get(&archive, &key(), &out, pick(&["t/a.txt", "t/b.txt"]), &hooks).unwrap_err();
    assert!(err.to_string().contains("No space left on device"), "{err}");
    assert_eq!(fs::read(out.join("t/a.txt")).unwrap(), b"saved by the user");
    assert_eq!(
        tree(&out),
        ["t", "t/a.txt"],
        "b.txt is removed; t holds the user's file, so it stays"
    );
    drop(dir);
}
