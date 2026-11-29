#![allow(clippy::unwrap_used)]
use super::*;

const ARCHIVE: &str = "/w/box.7z";

fn ops(typed: &[&str], glob: bool) -> Operands {
    let typed: Vec<String> = typed.iter().map(|s| s.to_string()).collect();
    Operands::parse(&typed, glob).unwrap()
}

fn select(typed: &[&str], glob: bool, names: &[&str]) -> Result<Vec<String>, NoMatch> {
    ops(typed, glob)
        .select_names(Path::new(ARCHIVE), names.iter().copied())
        .map(|set| set.into_iter().collect())
}

fn selected(typed: &[&str], glob: bool, names: &[&str]) -> Vec<String> {
    select(typed, glob, names).unwrap()
}

const TREE: &[&str] = &[
    "docs",
    "docs/a.pdf",
    "docs/sub/b.pdf",
    "docs/.private.pdf",
    "docs2/x.pdf",
    "report[1].pdf",
    "report1.pdf",
    ".hidden.pdf",
    "top.pdf",
    "top.pdf.bak",
    "notes/n.txt",
];

#[test]
fn literal_selects_only_its_own_name() {
    assert_eq!(selected(&["report[1].pdf"], false, TREE), ["report[1].pdf"]);
    assert_eq!(
        selected(&["top.pdf"], false, TREE),
        ["top.pdf"],
        "top.pdf.bak shares the prefix and is not under top.pdf"
    );
}

#[test]
fn literal_with_glob_characters_never_globs() {
    let err = select(&["report?.pdf"], false, TREE).unwrap_err();
    assert_eq!(
        err.to_string(),
        "report?.pdf matches no entry in /w/box.7z; did you mean report1.pdf?",
        "a literal `?` is an ordinary character"
    );
}

#[test]
fn operand_is_normalized_like_add() {
    assert_eq!(selected(&["/docs/./a.pdf"], false, TREE), ["docs/a.pdf"]);
    assert_eq!(selected(&["./top.pdf"], true, TREE), ["top.pdf"]);
}

#[test]
fn invalid_operands_are_refused_before_matching() {
    for (typed, reason) in [
        ("a/../b", "it has a `..` segment"),
        (".", "it is empty after normalization"),
        ("/", "it is empty after normalization"),
        ("", "it is empty after normalization"),
        ("a\\b", "it holds a NUL or a backslash"),
        ("a\0b", "it holds a NUL or a backslash"),
    ] {
        for glob in [false, true] {
            let err = Operands::parse(&[typed.to_string()], glob).unwrap_err();
            assert_eq!(
                err,
                OperandError::InvalidName {
                    operand: typed.to_string(),
                    reason: reason.to_string(),
                }
            );
            assert_eq!(err.to_string(), format!("{typed} is not a valid entry name: {reason}"));
        }
    }
}

#[test]
fn a_malformed_glob_is_refused() {
    let err = Operands::parse(&["docs/[a".to_string()], true).unwrap_err();
    assert!(
        matches!(&err, OperandError::BadGlob { operand, .. } if operand == "docs/[a"),
        "{err:?}"
    );
}

#[test]
fn a_directory_takes_its_subtree_slash_bounded() {
    assert_eq!(
        selected(&["docs"], false, TREE),
        ["docs", "docs/.private.pdf", "docs/a.pdf", "docs/sub/b.pdf"],
        "docs2/x.pdf is not under docs"
    );
}

#[test]
fn an_implicit_directory_selects_the_same_subtree() {
    let implicit = ["docs/a.pdf", "docs/sub/b.pdf", "docs2/x.pdf"];
    assert_eq!(selected(&["docs"], false, &implicit), ["docs/a.pdf", "docs/sub/b.pdf"]);
    assert_eq!(selected(&["docs/sub"], false, &implicit), ["docs/sub/b.pdf"]);
}

#[test]
fn a_proper_prefix_that_is_not_a_segment_selects_nothing() {
    assert!(select(&["doc"], false, TREE).is_err());
    assert!(select(&["docs/sub/b"], false, TREE).is_err());
}

#[test]
fn star_stays_within_one_segment() {
    assert_eq!(
        selected(&["*.pdf"], true, TREE),
        ["report1.pdf", "report[1].pdf", "top.pdf"]
    );
    assert_eq!(selected(&["docs/*.pdf"], true, TREE), ["docs/a.pdf"]);
}

#[test]
fn bracket_is_a_class_under_glob() {
    assert_eq!(selected(&["report[1].pdf"], true, TREE), ["report1.pdf"]);
    assert_eq!(selected(&["report?1?.pdf"], true, TREE), ["report[1].pdf"]);
}

#[test]
fn hidden_segments_need_a_literal_dot() {
    assert!(!selected(&["*.pdf"], true, TREE).contains(&".hidden.pdf".to_string()));
    assert_eq!(selected(&[".*.pdf"], true, TREE), [".hidden.pdf"]);
    assert_eq!(selected(&["docs/.*"], true, TREE), ["docs/.private.pdf"]);
    assert_eq!(
        selected(&["**/*.pdf"], true, TREE),
        [
            "docs/a.pdf",
            "docs/sub/b.pdf",
            "docs2/x.pdf",
            "report1.pdf",
            "report[1].pdf",
            "top.pdf"
        ],
        "`**` and `*` skip both hidden files"
    );
    assert_eq!(
        selected(&["**/.*.pdf"], true, TREE),
        [".hidden.pdf", "docs/.private.pdf"]
    );
}

#[test]
fn double_star_never_crosses_a_hidden_directory() {
    let names = ["a/.git/x.pdf", "a/y.pdf"];
    assert_eq!(selected(&["a/**/*.pdf"], true, &names), ["a/y.pdf"]);
    assert_eq!(selected(&["a/.git/**"], true, &names), ["a/.git/x.pdf"]);
}

#[test]
fn glob_matching_a_directory_takes_its_subtree() {
    assert_eq!(
        selected(&["doc?"], true, TREE),
        ["docs", "docs/.private.pdf", "docs/a.pdf", "docs/sub/b.pdf"],
        "a selected path takes its whole subtree, hidden entries included"
    );
    assert_eq!(selected(&["docs/s*"], true, TREE), ["docs/sub/b.pdf"]);
}

#[test]
fn trailing_double_star_needs_one_segment() {
    assert_eq!(
        selected(&["docs/**"], true, TREE),
        ["docs/a.pdf", "docs/sub/b.pdf"],
        "the `docs` entry itself stays; `docs/.private.pdf` is hidden"
    );
}

#[test]
fn per_segment_matcher_agrees_with_globset_on_visible_paths() {
    let paths = [
        "a",
        "a/b",
        "a/b/c",
        "a/x/b",
        "a/x/y/b",
        "b",
        "x/a/b",
        "a.pdf",
        "d/a.pdf",
        "d/e/a.pdf",
        "report1.pdf",
        "report[1].pdf",
    ];
    let patterns = [
        "a",
        "a/**",
        "**",
        "**/b",
        "a/**/b",
        "**/a/**",
        "*",
        "*/b",
        "a/*",
        "*.pdf",
        "**/*.pdf",
        "d/**/a.pdf",
        "report[1].pdf",
        "report?1?.pdf",
        "{a,b}",
    ];
    for pattern in patterns {
        let whole = GlobBuilder::new(pattern)
            .literal_separator(true)
            .build()
            .unwrap()
            .compile_matcher();
        let segments = compile(pattern, pattern).unwrap();
        for path in paths {
            let parts: Vec<&str> = path.split('/').collect();
            assert_eq!(
                glob_matches(&segments, &parts),
                whole.is_match(path),
                "pattern {pattern:?} on {path:?}"
            );
        }
    }
}

#[test]
fn overlapping_operands_union() {
    assert_eq!(
        selected(&["docs", "docs/a.pdf", "top.pdf"], false, TREE),
        ["docs", "docs/.private.pdf", "docs/a.pdf", "docs/sub/b.pdf", "top.pdf"]
    );
}

#[test]
fn any_operand_with_no_match_fails_the_whole_selection() {
    let err = select(&["top.pdf", "missing.pdf", "nope"], false, TREE).unwrap_err();
    assert_eq!(err.operand, "missing.pdf", "the first operand with no match is named");
    assert_eq!(err.archive, PathBuf::from(ARCHIVE));
    let err = select(&["*.txt"], true, TREE).unwrap_err();
    assert_eq!(err.to_string(), "*.txt matches no entry in /w/box.7z");
}

#[test]
fn an_empty_archive_matches_nothing() {
    assert!(select(&["a"], false, &[]).is_err());
    assert!(select(&["**"], true, &[]).is_err());
}

#[test]
fn selectable_paths_hold_every_implicit_directory() {
    let names: BTreeSet<&str> = ["a/b/c.txt", "d.txt"].into_iter().collect();
    let paths: Vec<&str> = selectable_paths(&names).into_iter().collect();
    assert_eq!(paths, ["a", "a/b", "a/b/c.txt", "d.txt"]);
}

#[test]
fn a_wrong_directory_suggests_the_entry_with_that_file_name() {
    let err = select(&["old/long/dir/b.pdf"], false, TREE).unwrap_err();
    assert_eq!(
        err.to_string(),
        "old/long/dir/b.pdf matches no entry in /w/box.7z; did you mean docs/sub/b.pdf?"
    );
}

#[test]
fn a_typo_suggests_the_closest_name_and_a_stranger_suggests_nothing() {
    let err = select(&["top.pfd"], false, TREE).unwrap_err();
    assert_eq!(err.suggestion.as_deref(), Some("top.pdf"));
    let err = select(&["zzzzzzzzzz"], false, TREE).unwrap_err();
    assert_eq!(err.suggestion, None);
    assert_eq!(err.to_string(), "zzzzzzzzzz matches no entry in /w/box.7z");
}

#[test]
fn a_glob_with_no_match_suggests_nothing() {
    let err = select(&["top.pd?x"], true, TREE).unwrap_err();
    assert_eq!(err.suggestion, None);
}

#[test]
fn rm_hints_glob_for_an_unmatched_glob_shaped_literal() {
    let typed = vec!["trip/*.png".to_string()];
    let err = Operands::parse(&typed, false)
        .unwrap()
        .offering_glob()
        .select_names(Path::new(ARCHIVE), TREE.iter().copied())
        .unwrap_err();
    assert!(err.glob_hint);
    assert!(
        err.to_string().ends_with("; pass --glob to match it as a pattern"),
        "{err}"
    );
}

#[test]
fn glob_hint_is_absent_without_offering_for_plain_names_and_under_glob() {
    // get: no --glob, so no hint
    let err = select(&["trip/*.png"], false, TREE).unwrap_err();
    assert!(!err.glob_hint);
    assert!(!err.to_string().contains("--glob"), "{err}");
    // rm of a plain name that misses
    let typed = vec!["nothing-like-it".to_string()];
    let err = Operands::parse(&typed, false)
        .unwrap()
        .offering_glob()
        .select_names(Path::new(ARCHIVE), TREE.iter().copied())
        .unwrap_err();
    assert!(!err.glob_hint);
    // rm already under --glob
    let typed = vec!["*.zzz".to_string()];
    let err = Operands::parse(&typed, true)
        .unwrap()
        .offering_glob()
        .select_names(Path::new(ARCHIVE), TREE.iter().copied())
        .unwrap_err();
    assert!(!err.glob_hint);
}

/// `place_names` with literal operands into `/out`, as `(entry, target)` pairs sorted by target.
fn placed(typed: &[&str], names: &[&str]) -> Result<Vec<(String, String)>, PlaceError> {
    let mut pairs: Vec<(String, String)> = ops(typed, false)
        .place_names(Path::new(ARCHIVE), Path::new("/out"), names.iter().copied())?
        .into_iter()
        .map(|p| (p.entry, p.target))
        .collect();
    pairs.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    Ok(pairs)
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(e, t)| (e.to_string(), t.to_string())).collect()
}

const TRIP: &[&str] = &[
    "trip/x.jpg",
    "trip/sub/y.jpg",
    "trip/sub/deep/z.jpg",
    "a/IMG_0001.jpg",
    "b/IMG_0001.jpg",
    "top.txt",
];

#[test]
fn a_file_operand_lands_under_its_last_segment() {
    assert_eq!(
        placed(&["trip/x.jpg"], TRIP).unwrap(),
        pairs(&[("trip/x.jpg", "x.jpg")])
    );
    assert_eq!(placed(&["top.txt"], TRIP).unwrap(), pairs(&[("top.txt", "top.txt")]));
}

#[test]
fn a_dir_operand_takes_its_subtree_under_its_last_segment() {
    assert_eq!(
        placed(&["trip/sub"], TRIP).unwrap(),
        pairs(&[
            ("trip/sub/deep/z.jpg", "sub/deep/z.jpg"),
            ("trip/sub/y.jpg", "sub/y.jpg")
        ])
    );
    assert_eq!(
        placed(&["trip"], TRIP).unwrap(),
        pairs(&[
            ("trip/sub/deep/z.jpg", "trip/sub/deep/z.jpg"),
            ("trip/sub/y.jpg", "trip/sub/y.jpg"),
            ("trip/x.jpg", "trip/x.jpg"),
        ])
    );
}

#[test]
fn overlapping_operands_place_the_shared_entry_under_both() {
    assert_eq!(
        placed(&["trip/sub", "trip/sub/y.jpg"], TRIP).unwrap(),
        pairs(&[
            ("trip/sub/deep/z.jpg", "sub/deep/z.jpg"),
            ("trip/sub/y.jpg", "sub/y.jpg"),
            ("trip/sub/y.jpg", "y.jpg"),
        ])
    );
}

#[test]
fn the_same_operand_twice_is_placed_once() {
    assert_eq!(
        placed(&["trip/x.jpg", "./trip/x.jpg"], TRIP).unwrap(),
        pairs(&[("trip/x.jpg", "x.jpg")])
    );
}

#[test]
fn two_operands_with_one_last_segment_are_refused() {
    let err = placed(&["a/IMG_0001.jpg", "b/IMG_0001.jpg"], TRIP).unwrap_err();
    assert_eq!(
        err.to_string(),
        "a/IMG_0001.jpg and b/IMG_0001.jpg would both be written to /out/IMG_0001.jpg; nothing was written; get them one at a time with different -o directories"
    );
    // A dir and a file of one name collide too, even though their entries differ.
    let err = placed(&["trip/sub", "sub"], &["trip/sub/y.jpg", "sub"]).unwrap_err();
    assert!(matches!(err, PlaceError::SameTarget(_)), "{err}");
}

#[test]
fn an_unmatched_get_operand_is_a_no_match() {
    let err = placed(&["trip/x.jpg", "trip/q.jpg"], TRIP).unwrap_err();
    assert!(
        matches!(&err, PlaceError::NoMatch(m) if m.operand == "trip/q.jpg"),
        "{err}"
    );
}

/// E1: the daemon builds the no-match message, and names an archive under the home dir as `~/...`.
#[test]
fn no_match_names_an_archive_under_home_with_a_tilde() {
    let home = std::env::home_dir().expect("a home dir");
    let miss = NoMatch {
        operand: "nope.pdf".to_string(),
        archive: home.join("docs/box.7z"),
        suggestion: None,
        glob_hint: false,
    };
    assert_eq!(miss.to_string(), "nope.pdf matches no entry in ~/docs/box.7z");
    let elsewhere = NoMatch {
        archive: PathBuf::from("/srv/box.7z"),
        ..miss
    };
    assert_eq!(elsewhere.to_string(), "nope.pdf matches no entry in /srv/box.7z");
}
