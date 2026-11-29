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
fn json_len_matches_serde_json() {
    for name in [
        "plain.pdf",
        "résumé.pdf",
        "quote\"back\\slash",
        "tab\tnew\nline\rcr",
        "bell\u{7}esc\u{1b}del\u{7f}",
        "\u{8}\u{c}",
        "日本語/ファイル",
    ] {
        assert_eq!(json_len(name), serde_json::to_string(name).unwrap().len(), "{name:?}");
    }
}

#[test]
fn preview_lists_everything_under_the_cap() {
    let removed: BTreeSet<String> = ["b", "a", "c"].iter().map(|s| s.to_string()).collect();
    assert_eq!(
        preview(&removed, NAME_PREVIEW_BYTES),
        (vec!["a".into(), "b".into(), "c".into()], 0)
    );
}

#[test]
fn preview_stops_at_the_byte_cap_and_counts_the_rest() {
    // Each name costs 3 + 2 quotes + 1 separator = 6 bytes.
    let removed: BTreeSet<String> = (0..10).map(|i| format!("n{i:02}")).collect();
    assert_eq!(
        preview(&removed, 18),
        (vec!["n00".into(), "n01".into(), "n02".into()], 7)
    );
    assert_eq!(
        preview(&removed, 17).1,
        8,
        "a name that does not fit whole is not listed"
    );
    assert_eq!(preview(&removed, 0), (Vec::new(), 10));
}

#[test]
fn preview_counts_escaped_bytes() {
    // `"\n"` costs 4 bytes encoded, 1 raw; with its separator 5.
    let removed: BTreeSet<String> = ["\n".to_string()].into_iter().collect();
    assert_eq!(preview(&removed, 4).1, 1);
    assert_eq!(preview(&removed, 5).1, 0);
}

#[test]
fn preview_of_many_names_fits_the_cap() {
    let removed: BTreeSet<String> = (0..20_000)
        .map(|i| format!("stress/many/d{:02}/f{i:05}.bin", i % 50))
        .collect();
    let (names, more) = preview(&removed, NAME_PREVIEW_BYTES);
    assert!(more > 0);
    assert_eq!(names.len() as u64 + more, 20_000);
    assert!(serde_json::to_string(&names).unwrap().len() <= NAME_PREVIEW_BYTES + 2);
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

fn info(name: &str, kind: lokr_core::engine::EntryKind, size: u64) -> EntryInfo {
    EntryInfo {
        name: name.to_string(),
        kind,
        size,
        crc32: None,
        block: None,
    }
}

#[test]
fn list_preview_sorts_and_reports_kind_and_size() {
    use lokr_core::engine::EntryKind;
    let entries = [
        info("b.txt", EntryKind::File, 5),
        info("a", EntryKind::Dir, 0),
        info("empty", EntryKind::EmptyFile, 0),
    ];
    let (listed, more) = list_preview(&entries, NAME_PREVIEW_BYTES).unwrap();
    assert_eq!(more, 0);
    let shown: Vec<_> = listed.iter().map(|e| (e.name.as_str(), e.kind, e.size)).collect();
    assert_eq!(
        shown,
        [
            ("a", lokr_ipc::ListedKind::Dir, 0),
            ("b.txt", lokr_ipc::ListedKind::File, 5),
            ("empty", lokr_ipc::ListedKind::File, 0),
        ]
    );
}

#[test]
fn list_preview_stops_at_the_cap_and_counts_the_rest() {
    use lokr_core::engine::EntryKind;
    let entries: Vec<EntryInfo> = (0..10).map(|i| info(&format!("n{i}"), EntryKind::File, 1)).collect();
    let one = serde_json::to_string(&lokr_ipc::ListedEntry {
        name: "n0".into(),
        kind: lokr_ipc::ListedKind::File,
        size: 1,
    })
    .unwrap()
    .len()
        + 1;
    let (listed, more) = list_preview(&entries, one * 3).unwrap();
    assert_eq!((listed.len(), more), (3, 7));
    assert_eq!(
        list_preview(&entries, one * 3 - 1).unwrap().1,
        8,
        "an entry that does not fit whole is not listed"
    );
    assert_eq!(list_preview(&entries, 0).unwrap().1, 10);
    assert_eq!(list_preview(&[], 0).unwrap(), (Vec::new(), 0));
}
