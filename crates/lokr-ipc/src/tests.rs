use super::*;

fn roundtrip_request(request: Request) {
    let line = encode_line(request.clone()).unwrap();
    assert!(line.ends_with('\n'));
    assert_eq!(line.matches('\n').count(), 1);
    assert_eq!(decode_line::<Request>(&line).unwrap(), request);
}

fn roundtrip_response(response: Response) {
    let line = encode_line(response.clone()).unwrap();
    assert_eq!(decode_line::<Response>(&line).unwrap(), response);
}

#[test]
fn every_request_round_trips() {
    roundtrip_request(Request::Unlock {
        archive: "/a.7z".into(),
        password: Zeroizing::new("pw".to_string()),
    });
    roundtrip_request(Request::Add {
        archive: "/a.7z".into(),
        paths: vec![AddPath { path: "/w/x".into() }, AddPath { path: "/y".into() }],
        cwd: "/".into(),
        replace: false,
    });
    roundtrip_request(Request::Add {
        archive: "/a.7z".into(),
        paths: vec![AddPath { path: "/w/x".into() }],
        cwd: "/w".into(),
        replace: true,
    });
    roundtrip_request(Request::Checkout {
        archive: "/a.7z".into(),
        duration: Some("1h".into()),
    });
    roundtrip_request(Request::Checkout {
        archive: "/a.7z".into(),
        duration: None,
    });
    roundtrip_request(Request::Checkin {
        id_or_archive: "a1b2c3".into(),
        prune: false,
    });
    roundtrip_request(Request::Checkin {
        id_or_archive: "/a.7z".into(),
        prune: true,
    });
    roundtrip_request(Request::Merge {
        src: "/s.7z".into(),
        dst: "/d.7z".into(),
    });
    roundtrip_request(Request::Remove {
        archive: "/a.7z".into(),
        names: vec!["docs".into(), "report[1].pdf".into()],
        glob: false,
    });
    roundtrip_request(Request::Remove {
        archive: "/a.7z".into(),
        names: vec!["*.pdf".into()],
        glob: true,
    });
    roundtrip_request(Request::Lock {
        archive: Some("/a.7z".into()),
        all: false,
    });
    roundtrip_request(Request::Lock {
        archive: None,
        all: true,
    });
    roundtrip_request(Request::Status);
}

#[test]
fn every_response_round_trips() {
    roundtrip_response(Response::Ok {
        result: OpResult::Unlocked,
    });
    roundtrip_response(Response::Ok {
        result: OpResult::Added {
            added: 1,
            replaced: 2,
            unchanged: 3,
            kept: vec![KeptSource {
                path: "/w/a.txt".into(),
                left_at: "/w/.a.txt.lokr-del-42".into(),
                reason: "changed during add".into(),
            }],
            entries: vec![
                AddedEntry {
                    name: "a.txt".into(),
                    kept_both_of: None,
                },
                AddedEntry {
                    name: "notes.lokr-ba7816bf.txt".into(),
                    kept_both_of: Some("notes.txt".into()),
                },
            ],
            more: 4,
        },
    });
    roundtrip_response(Response::Ok {
        result: OpResult::CheckedOut {
            id: "a1b2c3".into(),
            dir: "/run/x".into(),
            expires_at: "2026-11-27T18:00:00Z".into(),
        },
    });
    roundtrip_response(Response::Ok {
        result: OpResult::CheckedIn {
            id: "a1b2c3d4".into(),
            archive: "/a.7z".into(),
            written: 2,
            saved_as: vec![SavedAs {
                name: "a.pdf".into(),
                saved_as: "a.lokr-0123abcd.pdf".into(),
            }],
            deleted: vec!["d".into(), "one.log".into()],
            deleted_more: 3,
            deleted_unknown: true,
            pruned: 4,
        },
    });
    roundtrip_response(Response::Ok {
        result: OpResult::Merged {
            added: 1,
            deduped: 4,
            renamed: vec![SavedAs {
                name: "a.pdf".into(),
                saved_as: "a.lokr-0123abcd.pdf".into(),
            }],
            kept: None,
        },
    });
    roundtrip_response(Response::Ok {
        result: OpResult::Merged {
            added: 0,
            deduped: 2,
            renamed: Vec::new(),
            kept: Some(KeptSource {
                path: "/d/old.7z".into(),
                left_at: "/d/.old.7z.lokr-del-7".into(),
                reason: "SRC's name was taken".into(),
            }),
        },
    });
    roundtrip_response(Response::Ok {
        result: OpResult::Removed {
            removed: 3,
            names: vec!["a.pdf".into(), "docs/b.pdf".into()],
            more: 1,
        },
    });
    roundtrip_response(Response::Ok {
        result: OpResult::Status(StatusReport {
            unlocked: vec!["/a.7z".into()],
            checkouts: vec![CheckoutInfo {
                id: "a1b2c3".into(),
                archive: "/a.7z".into(),
                expires_at: "2026-11-27T18:00:00Z".into(),
                unsaved_edits: true,
                fix: Some("lokr unlock /a.7z".into()),
            }],
            watchers: vec![
                WatcherInfo {
                    path: "/w".into(),
                    archive: "s.7z".into(),
                    state: WatchState::Inactive {
                        reason: "watch path /w does not exist".into(),
                    },
                },
                WatcherInfo {
                    path: "/v".into(),
                    archive: "/v/v.7z".into(),
                    state: WatchState::WaitingForKey { pending: 1 },
                },
                WatcherInfo {
                    path: "/u".into(),
                    archive: "/u/u.7z".into(),
                    state: WatchState::KeyError {
                        pending: 2,
                        message: "cannot stat /u/u.7z".into(),
                    },
                },
                WatcherInfo {
                    path: "/t".into(),
                    archive: "/t/t.7z".into(),
                    state: WatchState::Watching { pending: 0 },
                },
            ],
            memory: MemoryLock::NotLocked { limit: 8_388_608 },
        }),
    });
    roundtrip_response(Response::NeedPassword {
        archive: "/a.7z".into(),
        create: true,
        checkout: None,
    });
    roundtrip_response(Response::NeedPassword {
        archive: "/a.7z".into(),
        create: false,
        checkout: Some("a1b2c3d4".into()),
    });
    roundtrip_response(Response::Ok {
        result: OpResult::Locked {
            archives: vec!["/a.7z".into(), "/b.7z".into()],
        },
    });
    roundtrip_response(Response::Ok {
        result: OpResult::Locked { archives: Vec::new() },
    });
    roundtrip_response(Response::Error { message: "nope".into() });
}

#[test]
fn lock_wire_shape_is_tagged() {
    let line = encode_line(Request::Lock {
        archive: Some("/a.7z".into()),
        all: false,
    })
    .unwrap();
    assert_eq!(
        line,
        "{\"version\":2,\"type\":\"lock\",\"archive\":\"/a.7z\",\"all\":false}\n"
    );
    let shown = format!(
        "{:?}",
        Request::Lock {
            archive: None,
            all: true
        }
    );
    assert_eq!(shown, "Lock { archive: None, all: true }");
}

#[test]
fn wire_shape_is_tagged_and_versioned() {
    let line = encode_line(Request::Status).unwrap();
    assert_eq!(line, "{\"version\":2,\"type\":\"status\"}\n");
    let line = encode_line(Request::Checkin {
        id_or_archive: "q".into(),
        prune: true,
    })
    .unwrap();
    assert_eq!(
        line,
        "{\"version\":2,\"type\":\"checkin\",\"id_or_archive\":\"q\",\"prune\":true}\n"
    );
}

/// G4: a watcher's state is flattened into its object, tagged `state`, kebab-case.
#[test]
fn watcher_state_is_flattened_and_tagged() {
    let info = WatcherInfo {
        path: "/w".into(),
        archive: "/w/w.7z".into(),
        state: WatchState::WaitingForKey { pending: 1 },
    };
    assert_eq!(
        serde_json::to_string(&info).unwrap(),
        "{\"path\":\"/w\",\"archive\":\"/w/w.7z\",\"state\":\"waiting-for-key\",\"pending\":1}"
    );
}

#[test]
fn version_mismatch_names_both_versions() {
    let err = decode_line::<Request>("{\"version\":99,\"type\":\"status\"}").unwrap_err();
    assert_eq!(err, WireError::VersionMismatch { ours: 2, theirs: 99 });
    let text = err.to_string();
    assert!(text.contains('2') && text.contains("99"), "{text}");
}

#[test]
fn missing_version_is_malformed() {
    assert!(matches!(
        decode_line::<Request>("{\"type\":\"status\"}"),
        Err(WireError::Malformed(_))
    ));
}

#[test]
fn unknown_type_and_garbage_are_malformed() {
    assert!(matches!(
        decode_line::<Request>("{\"version\":2,\"type\":\"explode\"}"),
        Err(WireError::Malformed(_))
    ));
    assert!(matches!(
        decode_line::<Request>("not json"),
        Err(WireError::Malformed(_))
    ));
}

#[test]
fn oversized_line_is_refused() {
    let line = "x".repeat(MAX_LINE_BYTES + 1);
    assert_eq!(
        decode_line::<Request>(&line).unwrap_err(),
        WireError::TooLong {
            len: MAX_LINE_BYTES + 1
        }
    );
}

#[test]
fn unlock_debug_is_redacted() {
    let request = Request::Unlock {
        archive: "/a.7z".into(),
        password: Zeroizing::new("hunter2-secret".to_string()),
    };
    let shown = format!("{request:?}");
    assert!(!shown.contains("hunter2-secret"), "{shown}");
    assert!(shown.contains("password: <redacted>"), "{shown}");
    assert!(shown.contains("/a.7z"));
    let pretty = format!("{request:#?}");
    assert!(!pretty.contains("hunter2-secret"), "{pretty}");
}

#[test]
fn remove_debug_shows_every_field() {
    let request = Request::Remove {
        archive: "/a.7z".into(),
        names: vec!["docs".into()],
        glob: true,
    };
    let shown = format!("{request:?}");
    assert_eq!(shown, r#"Remove { archive: "/a.7z", names: ["docs"], glob: true }"#);
}

#[test]
fn remove_wire_shape_is_tagged() {
    let line = encode_line(Request::Remove {
        archive: "/a.7z".into(),
        names: vec!["x".into()],
        glob: false,
    })
    .unwrap();
    assert_eq!(
        line,
        "{\"version\":2,\"type\":\"remove\",\"archive\":\"/a.7z\",\"names\":[\"x\"],\"glob\":false}\n"
    );
}

#[test]
fn encode_line_into_matches_encode_line() {
    let request = Request::Unlock {
        archive: "/a.7z".into(),
        password: Zeroizing::new("pw".to_string()),
    };
    let mut out = Vec::with_capacity(MAX_LINE_BYTES + 1);
    encode_line_into(&request, &mut out).unwrap();
    assert_eq!(out, encode_line(&request).unwrap().into_bytes());
    assert_eq!(
        decode_line::<Request>(std::str::from_utf8(&out).unwrap()).unwrap(),
        request
    );
}

#[test]
fn encode_line_into_refuses_oversized_line() {
    let request = Request::Checkin {
        id_or_archive: "x".repeat(MAX_LINE_BYTES),
        prune: false,
    };
    let mut out = Vec::new();
    assert!(matches!(
        encode_line_into(&request, &mut out),
        Err(WireError::TooLong { .. })
    ));
}

#[test]
fn list_round_trips_and_its_wire_shape_is_tagged() {
    roundtrip_request(Request::List {
        archive: "/a.7z".into(),
    });
    assert_eq!(
        format!(
            "{:?}",
            Request::List {
                archive: "/a.7z".into()
            }
        ),
        r#"List { archive: "/a.7z" }"#
    );
    roundtrip_response(Response::Ok {
        result: OpResult::Listed {
            entries: vec![
                ListedEntry {
                    name: "trip".into(),
                    kind: ListedKind::Dir,
                    size: 0,
                },
                ListedEntry {
                    name: "trip/a.jpg".into(),
                    kind: ListedKind::File,
                    size: 2048,
                },
            ],
            more: 7,
        },
    });
    assert_eq!(
        encode_line(Request::List {
            archive: "/a.7z".into()
        })
        .unwrap(),
        "{\"version\":2,\"type\":\"list\",\"archive\":\"/a.7z\"}\n"
    );
}

#[test]
fn get_round_trips_and_its_wire_shape_is_tagged() {
    let request = Request::Get {
        archive: "/a.7z".into(),
        names: vec!["trip/a.jpg".into(), "notes.txt".into()],
        dir: "/out".into(),
    };
    roundtrip_request(request.clone());
    assert_eq!(
        format!("{request:?}"),
        r#"Get { archive: "/a.7z", names: ["trip/a.jpg", "notes.txt"], dir: "/out" }"#
    );
    assert_eq!(
        encode_line(request).unwrap(),
        "{\"version\":2,\"type\":\"get\",\"archive\":\"/a.7z\",\"names\":[\"trip/a.jpg\",\"notes.txt\"],\"dir\":\"/out\"}\n"
    );
    roundtrip_response(Response::Ok {
        result: OpResult::Got {
            dir: "/out".into(),
            written: 3,
            names: vec!["notes.txt".into(), "trip/a.jpg".into()],
            more: 1,
        },
    });
}

#[test]
fn checkout_ids_are_eight_lowercase_hex_digits() {
    assert!(is_checkout_id("0123abcd"));
    for bad in ["0123abc", "0123abcde", "0123ABCD", "../../x1", "a1b2c3d/", "bx.7z", ""] {
        assert!(!is_checkout_id(bad), "{bad}");
    }
}

#[test]
fn move_round_trips_and_its_wire_shape_is_tagged() {
    let request = Request::Move {
        archive: "/a.7z".into(),
        from: vec!["trip/a.jpg".into(), "notes".into()],
        to: "2024/".into(),
    };
    roundtrip_request(request.clone());
    assert_eq!(
        format!("{request:?}"),
        r#"Move { archive: "/a.7z", from: ["trip/a.jpg", "notes"], to: "2024/" }"#
    );
    assert_eq!(
        encode_line(request).unwrap(),
        "{\"version\":2,\"type\":\"move\",\"archive\":\"/a.7z\",\"from\":[\"trip/a.jpg\",\"notes\"],\"to\":\"2024/\"}\n"
    );
    let moved = Response::Ok {
        result: OpResult::Moved {
            moved: 2,
            entries: vec![MovedEntry {
                from: "trip/a.jpg".into(),
                to: "2024/a.jpg".into(),
            }],
            more: 1,
        },
    };
    roundtrip_response(moved.clone());
    assert!(
        encode_line(moved).unwrap().contains(
            r#""result":{"op":"moved","moved":2,"entries":[{"from":"trip/a.jpg","to":"2024/a.jpg"}],"more":1}"#
        )
    );
}

#[test]
fn ready_and_passwd_round_trip() {
    roundtrip_request(Request::Ready {
        archive: "/a.7z".into(),
    });
    roundtrip_request(Request::Passwd {
        archive: "/a.7z".into(),
        new_password: Zeroizing::new("new-pw".to_string()),
    });
    roundtrip_response(Response::Ok {
        result: OpResult::Ready,
    });
    roundtrip_response(Response::Ok {
        result: OpResult::Rekeyed,
    });
    let line = encode_line(Request::Ready {
        archive: "/a.7z".into(),
    })
    .unwrap();
    assert_eq!(line, "{\"version\":2,\"type\":\"ready\",\"archive\":\"/a.7z\"}\n");
}

#[test]
fn passwd_debug_is_redacted() {
    let request = Request::Passwd {
        archive: "/a.7z".into(),
        new_password: Zeroizing::new("hunter2-new-secret".to_string()),
    };
    let shown = format!("{request:?}");
    assert!(!shown.contains("hunter2-new-secret"), "{shown}");
    assert_eq!(shown, r#"Passwd { archive: "/a.7z", new_password: <redacted> }"#);
    let pretty = format!("{request:#?}");
    assert!(!pretty.contains("hunter2-new-secret"), "{pretty}");
}

#[test]
fn memory_lock_wire_shape() {
    assert_eq!(serde_json::to_string(&MemoryLock::Locked).unwrap(), r#""locked""#);
    assert_eq!(
        serde_json::to_string(&MemoryLock::NotLocked { limit: 8_388_608 }).unwrap(),
        r#"{"not-locked":{"limit":8388608}}"#
    );
    assert_eq!(
        serde_json::from_str::<MemoryLock>(r#"{"not-locked":{"limit":65536}}"#).unwrap(),
        MemoryLock::NotLocked { limit: 65_536 }
    );
    assert!(serde_json::from_str::<MemoryLock>(r#""unlocked""#).is_err());
}
