#![allow(clippy::unwrap_used)]
use super::*;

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

fn info(name: &str, kind: lokr_core::engine::EntryKind, size: u64) -> EntryInfo {
    EntryInfo {
        name: name.to_string(),
        kind,
        size,
        crc32: None,
        block: None,
        anti: false,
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
