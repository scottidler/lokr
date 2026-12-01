#![allow(clippy::unwrap_used)]
use std::time::{Duration, SystemTime};

use super::*;

fn stamp(path: &Path) -> SrcStamp {
    SrcStamp::of(&fs::symlink_metadata(path).unwrap())
}

/// Both times are nanoseconds since the epoch: seconds times 10^9 plus the nanoseconds part.
#[test]
fn stamp_times_are_nanoseconds_since_the_epoch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("src.7z");
    fs::write(&path, b"src").unwrap();
    let mtime = SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(mtime)
        .unwrap();

    let metadata = fs::symlink_metadata(&path).unwrap();
    let stamp = SrcStamp::of(&metadata);
    assert_eq!(stamp.mtime_ns, 1_700_000_000_123_456_789);
    assert_eq!(stamp.ctime_ns.div_euclid(NANOS_PER_SEC), i128::from(metadata.ctime()));
    assert_eq!(
        stamp.ctime_ns.rem_euclid(NANOS_PER_SEC),
        i128::from(metadata.ctime_nsec())
    );
}

fn delete_with(src: &Path, hook: PathHookFn) -> SrcOutcome {
    let before = stamp(src);
    let hooks = WriteHooks {
        before_src_delete: Some(hook),
        ..WriteHooks::default()
    };
    delete_src(src, &before, &hooks)
}

type PathHookFn = crate::engine::PathHook;

/// SRC gone before the delete is a change, not a stat error.
#[test]
fn src_gone_before_delete_is_kept_as_changed() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.7z");
    fs::write(&src, b"src").unwrap();
    let outcome = delete_with(&src, Box::new(|src| fs::remove_file(src)));
    assert_eq!(
        outcome,
        SrcOutcome::Kept {
            left_at: src,
            reason: SRC_CHANGED.to_string(),
        }
    );
}

/// An lstat that fails for another reason (here a file where SRC's directory was) names the error.
#[test]
fn src_that_cannot_be_stat_names_the_error() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    let src = sub.join("src.7z");
    fs::write(&src, b"src").unwrap();
    let hook_sub = sub.clone();
    let outcome = delete_with(
        &src,
        Box::new(move |src| {
            fs::remove_file(src)?;
            fs::remove_dir(&hook_sub)?;
            fs::write(&hook_sub, b"not a directory")
        }),
    );
    let SrcOutcome::Kept { left_at, reason } = outcome else {
        panic!("SRC must be kept: {outcome:?}");
    };
    assert_eq!(left_at, src);
    assert!(reason.starts_with("cannot stat SRC: "), "{reason}");
}

/// A stranger at the delete name that cannot go back for a reason other than a taken name stays
/// there, and the reason says why.
#[test]
fn restore_that_fails_otherwise_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let merged = dir.path().join("merged");
    fs::write(&merged, b"the inode merged").unwrap();
    let before = stamp(&merged);
    let staged = dir.path().join("staged");
    fs::write(&staged, b"a stranger").unwrap();
    let src = dir.path().join("gone").join("src.7z");

    let SrcOutcome::Kept { left_at, reason } = unlink_staged(&src, &staged, &before) else {
        panic!("the stranger must be kept");
    };
    assert_eq!(left_at, staged);
    assert!(
        reason.starts_with(&format!("{SRC_CHANGED}; cannot rename it back to {}: ", src.display())),
        "{reason}"
    );
    assert_eq!(fs::read(&staged).unwrap(), b"a stranger");
}
