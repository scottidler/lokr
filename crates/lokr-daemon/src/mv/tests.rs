#![allow(clippy::unwrap_used)]
use super::*;

const ARCHIVE: &str = "/w/box.7z";

/// `(name, kind)`: `/` at the end of a name marks an explicit dir entry, `!` an empty file.
fn entries(list: &[&str]) -> Vec<EntryInfo> {
    list.iter()
        .map(|spec| {
            let (name, kind) = if let Some(dir) = spec.strip_suffix('/') {
                (dir, EntryKind::Dir)
            } else if let Some(empty) = spec.strip_suffix('!') {
                (empty, EntryKind::EmptyFile)
            } else {
                (*spec, EntryKind::File)
            };
            EntryInfo {
                name: name.to_string(),
                kind,
                size: 0,
                crc32: None,
                block: None,
                anti: false,
            }
        })
        .collect()
}

fn plan(from: &[&str], to: &str, tree: &[&str]) -> Result<RenamePlan, MoveError> {
    let from: Vec<String> = from.iter().map(|s| s.to_string()).collect();
    MoveOperands::parse(&from, to)
        .unwrap()
        .plan(Path::new(ARCHIVE), &entries(tree))
}

fn renames(plan: &RenamePlan) -> Vec<(&str, &str)> {
    plan.rename.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect()
}

fn dirs(plan: &RenamePlan) -> Vec<&str> {
    plan.dirs.iter().map(String::as_str).collect()
}

const TREE: &[&str] = &[
    "trip/a.jpg",
    "trip/b.jpg",
    "trip/sub/",
    "trip/sub/c.jpg",
    "docs/",
    "docs/x.pdf",
    "empty!",
    "hollow/",
    "top.txt",
];

#[test]
fn trailing_slash_moves_into_a_new_dir_and_creates_it() {
    let got = plan(&["trip/a.jpg"], "2024/", TREE).unwrap();
    assert_eq!(renames(&got), [("trip/a.jpg", "2024/a.jpg")]);
    assert_eq!(dirs(&got), ["2024"]);
}

#[test]
fn the_trailing_slash_is_read_before_normalization() {
    // Normalized, `2024/` is `2024`: without the slash a missing name is a rename target.
    assert_eq!(
        renames(&plan(&["trip/a.jpg"], "2024", TREE).unwrap()),
        [("trip/a.jpg", "2024")]
    );
    assert_eq!(
        renames(&plan(&["trip/a.jpg"], "2024//", TREE).unwrap()),
        [("trip/a.jpg", "2024/a.jpg")]
    );
}

#[test]
fn an_existing_explicit_or_implicit_dir_is_a_dir_target() {
    let explicit = plan(&["top.txt"], "docs", TREE).unwrap();
    assert_eq!(renames(&explicit), [("top.txt", "docs/top.txt")]);
    assert!(explicit.dirs.is_empty(), "docs exists");
    // `trip` has no dir entry: it is a prefix of entry names.
    let implicit = plan(&["top.txt"], "trip", TREE).unwrap();
    assert_eq!(renames(&implicit), [("top.txt", "trip/top.txt")]);
    assert!(implicit.dirs.is_empty());
}

#[test]
fn a_rename_takes_a_dir_subtree_explicit_and_implicit() {
    let explicit = plan(&["trip/sub"], "photos", TREE).unwrap();
    assert_eq!(
        renames(&explicit),
        [("trip/sub", "photos"), ("trip/sub/c.jpg", "photos/c.jpg")]
    );
    let implicit = plan(&["trip"], "2023/trip", TREE).unwrap();
    assert_eq!(
        renames(&implicit),
        [
            ("trip/a.jpg", "2023/trip/a.jpg"),
            ("trip/b.jpg", "2023/trip/b.jpg"),
            ("trip/sub", "2023/trip/sub"),
            ("trip/sub/c.jpg", "2023/trip/sub/c.jpg"),
        ]
    );
    assert_eq!(dirs(&implicit), ["2023"]);
}

#[test]
fn empty_files_and_empty_dirs_move() {
    let got = plan(&["empty", "hollow"], "docs/", TREE).unwrap();
    assert_eq!(renames(&got), [("empty", "docs/empty"), ("hollow", "docs/hollow")]);
}

#[test]
fn several_sources_need_a_dir_target() {
    let err = plan(&["top.txt", "empty"], "new", TREE).unwrap_err();
    assert_eq!(
        err.to_string(),
        "moving several entries needs a directory: new is not a directory of /w/box.7z; end it with / to create one"
    );
    let got = plan(&["top.txt", "empty"], "new/", TREE).unwrap();
    assert_eq!(renames(&got), [("empty", "new/empty"), ("top.txt", "new/top.txt")]);
}

#[test]
fn missing_parents_are_created_at_every_level() {
    let got = plan(&["top.txt"], "a/b/c.txt", TREE).unwrap();
    assert_eq!(renames(&got), [("top.txt", "a/b/c.txt")]);
    assert_eq!(dirs(&got), ["a", "a/b"]);
}

#[test]
fn an_existing_target_is_refused() {
    assert_eq!(
        plan(&["top.txt"], "empty", TREE).unwrap_err(),
        MoveError::TargetExists {
            target: "empty".into(),
            archive: ARCHIVE.into()
        }
    );
    // Into a dir that already holds the name, file or dir.
    let tree = [TREE, &["docs/top.txt", "docs/sub/z"]].concat();
    assert!(matches!(
        plan(&["top.txt"], "docs/", &tree).unwrap_err(),
        MoveError::TargetExists { target, .. } if target == "docs/top.txt"
    ));
    assert!(matches!(
        plan(&["trip/sub"], "docs", &tree).unwrap_err(),
        MoveError::TargetExists { target, .. } if target == "docs/sub"
    ));
}

#[test]
fn from_equal_to_is_refused() {
    assert_eq!(
        plan(&["top.txt"], "top.txt", TREE).unwrap_err(),
        MoveError::SameName {
            from: "top.txt".into(),
            target: "top.txt".into()
        }
    );
    assert!(matches!(
        plan(&["trip/a.jpg"], "trip/", TREE).unwrap_err(),
        MoveError::SameName { .. }
    ));
}

#[test]
fn a_dir_into_its_own_subtree_is_refused() {
    assert_eq!(
        plan(&["trip"], "trip/sub/", TREE).unwrap_err(),
        MoveError::IntoItself {
            from: "trip".into(),
            target: "trip/sub/trip".into()
        }
    );
    assert!(matches!(
        plan(&["trip"], "trip/new", TREE).unwrap_err(),
        MoveError::IntoItself { .. }
    ));
}

#[test]
fn two_sources_on_one_target_are_refused() {
    let tree = [TREE, &["other/a.jpg"]].concat();
    assert_eq!(
        plan(&["trip/a.jpg", "other/a.jpg"], "docs/", &tree).unwrap_err(),
        MoveError::SameTarget {
            first: "trip/a.jpg".into(),
            second: "other/a.jpg".into(),
            target: "docs/a.jpg".into()
        }
    );
    assert!(matches!(
        plan(&["top.txt", "./top.txt"], "docs/", TREE).unwrap_err(),
        MoveError::SameTarget { .. }
    ));
}

#[test]
fn overlapping_sources_are_refused() {
    assert_eq!(
        plan(&["trip", "trip/a.jpg"], "docs/", TREE).unwrap_err(),
        MoveError::Overlap {
            outer: "trip".into(),
            inner: "trip/a.jpg".into()
        }
    );
    assert!(matches!(
        plan(&["trip/sub/c.jpg", "trip"], "docs/", TREE).unwrap_err(),
        MoveError::Overlap { .. }
    ));
}

#[test]
fn an_unmatched_source_names_the_closest_entry() {
    let err = plan(&["trip/a.jpeg"], "docs/", TREE).unwrap_err();
    assert_eq!(
        err.to_string(),
        "trip/a.jpeg matches no entry in /w/box.7z; did you mean trip/a.jpg?"
    );
}

#[test]
fn a_bad_target_name_is_refused_at_parse() {
    let err = MoveOperands::parse(&["a".to_string()], "../x").unwrap_err();
    assert_eq!(err.to_string(), "../x is not a valid entry name: it has a `..` segment");
    assert!(MoveOperands::parse(&["a".to_string()], "/").is_err());
}

#[test]
fn preview_lists_pairs_under_the_byte_cap() {
    let renamed: BTreeMap<String, String> = (0..10).map(|i| (format!("a{i}"), format!("b{i}"))).collect();
    let (all, more) = preview(&renamed, 64 * 1024).unwrap();
    assert_eq!((all.len(), more), (10, 0));
    assert_eq!(
        all[0],
        MovedEntry {
            from: "a0".into(),
            to: "b0".into()
        }
    );
    // `{"from":"a0","to":"b0"}` is 23 bytes, plus 1 for the separator.
    let (some, more) = preview(&renamed, 48).unwrap();
    assert_eq!((some.len(), more), (2, 8));
    assert_eq!(preview(&renamed, 47).unwrap().1, 9);
}
