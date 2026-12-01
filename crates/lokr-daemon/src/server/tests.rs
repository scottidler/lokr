#![allow(clippy::unwrap_used)]
use std::io;
use std::os::fd::BorrowedFd;
use std::path::PathBuf;

use lokr_ipc::{AddPath, PROTOCOL_VERSION, encode_line};
use tokio::sync::oneshot;

use super::*;
use crate::peer::SoPeerCred;

const PW: &str = "server-test-password";

/// A test daemon never calls `lock_memory`, so its memory is not locked.
const NOT_LOCKED: MemoryLock = MemoryLock::NotLocked { limit: 0 };

struct ForeignPeer(u32);

impl PeerCredentials for ForeignPeer {
    fn peer_uid(&self, _: BorrowedFd<'_>) -> io::Result<u32> {
        Ok(self.0)
    }
}

fn own_uid() -> u32 {
    nix::unistd::getuid().as_raw()
}

fn daemon_with(peer: Box<dyn PeerCredentials>, io_timeout: Duration) -> Arc<Daemon> {
    Arc::new(Daemon::new(
        KeyStore::default(),
        own_uid(),
        peer,
        io_timeout,
        PathBuf::from("/nonexistent/lokr-runtime"),
        NOT_LOCKED,
    ))
}

fn daemon() -> Arc<Daemon> {
    daemon_with(Box::new(SoPeerCred), Duration::from_secs(5))
}

/// A daemon whose runtime dir is a real, private `run` dir under `real`: one that writes
/// archives needs it for the lock dir.
fn daemon_in(real: &std::path::Path) -> Arc<Daemon> {
    let runtime_dir = real.join("run");
    crate::instance::prepare_runtime_dir(&runtime_dir, own_uid()).unwrap();
    Arc::new(Daemon::new(
        KeyStore::default(),
        own_uid(),
        Box::new(SoPeerCred),
        Duration::from_secs(5),
        runtime_dir,
        NOT_LOCKED,
    ))
}

/// Send `bytes` on a fresh socketpair served by `daemon`; return what the daemon wrote back
/// before closing (an error when it closed with our bytes unread: ECONNRESET).
async fn send_raw(daemon: &Arc<Daemon>, bytes: &[u8]) -> io::Result<String> {
    let (mut client, server) = UnixStream::pair().unwrap();
    let task = tokio::spawn(serve_connection(Arc::clone(daemon), server));
    // The daemon may answer and close before reading everything (an oversized line), so a failed
    // write is not the verdict; what comes back is.
    if let Err(e) = client.write_all(bytes).await {
        assert_eq!(e.kind(), io::ErrorKind::BrokenPipe, "{e}");
    }
    let mut out = String::new();
    let read = client.read_to_string(&mut out).await;
    task.await.unwrap();
    read.map(|_| out)
}

async fn exchange_raw(daemon: &Arc<Daemon>, bytes: &[u8]) -> Response {
    decode_line::<Response>(&send_raw(daemon, bytes).await.unwrap()).unwrap()
}

async fn exchange(daemon: &Arc<Daemon>, request: Request) -> Response {
    exchange_raw(daemon, encode_line(&request).unwrap().as_bytes()).await
}

fn unlock_request(archive: &std::path::Path) -> Request {
    Request::Unlock {
        archive: archive.display().to_string(),
        password: Zeroizing::new(PW.to_string()),
    }
}

fn unlocked(daemon: &Daemon) -> Vec<PathBuf> {
    lock_keys(&daemon.keys).unwrap().unlocked()
}

fn scratch() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().canonicalize().unwrap();
    (dir, real)
}

fn error_message(response: Response) -> String {
    match response {
        Response::Error { message } => message,
        other => panic!("expected an error, got {other:?}"),
    }
}

#[tokio::test]
async fn rejects_foreign_uid() {
    let (dir, real) = scratch();
    let archive = real.join("new.7z");

    let foreign = daemon_with(Box::new(ForeignPeer(own_uid() + 1)), Duration::from_secs(5));
    let line = encode_line(unlock_request(&archive)).unwrap();
    match send_raw(&foreign, line.as_bytes()).await {
        Ok(reply) => assert!(reply.is_empty(), "a foreign peer got a reply: {reply}"),
        Err(e) => assert_eq!(e.kind(), io::ErrorKind::ConnectionReset, "{e}"),
    }
    assert!(unlocked(&foreign).is_empty(), "a foreign peer's unlock was cached");

    // Control: the same request from our own uid is served.
    let own = daemon();
    let response = exchange(&own, unlock_request(&archive)).await;
    assert_eq!(
        response,
        Response::Ok {
            result: OpResult::Unlocked
        }
    );
    assert_eq!(unlocked(&own), vec![archive]);
    drop(dir);
}

#[test]
fn unlock_debug_is_redacted() {
    let request = Request::Unlock {
        archive: "/a.7z".into(),
        password: Zeroizing::new("hunter2-secret".to_string()),
    };
    let line = request_log_line(&request);
    assert!(!line.contains("hunter2-secret"), "{line}");
    assert!(line.contains("password: <redacted>"), "{line}");
    assert!(line.contains("/a.7z"), "{line}");
}

#[tokio::test]
async fn status_lists_unlocked_names() {
    let (dir, real) = scratch();
    let d = daemon();
    exchange(&d, unlock_request(&real.join("a.7z"))).await;
    let response = exchange(&d, Request::Status).await;
    let Response::Ok {
        result: OpResult::Status(report),
    } = response
    else {
        panic!("expected status, got {response:?}");
    };
    assert_eq!(report.unlocked, vec![real.join("a.7z").display().to_string()]);
    drop(dir);
}

#[tokio::test]
async fn oversized_line_is_refused() {
    let d = daemon();
    let message = error_message(exchange_raw(&d, &vec![b'x'; MAX_LINE_BYTES + 1]).await);
    assert!(message.contains("exceeds"), "{message}");
}

#[tokio::test]
async fn idle_client_is_dropped_after_timeout() {
    let d = daemon_with(Box::new(SoPeerCred), Duration::from_millis(200));
    let message = error_message(exchange_raw(&d, b"").await);
    assert!(message.contains("no request line within"), "{message}");
}

#[tokio::test]
async fn version_mismatch_names_both_versions() {
    let d = daemon();
    let line = format!("{{\"version\":{},\"type\":\"status\"}}\n", PROTOCOL_VERSION + 98);
    let message = error_message(exchange_raw(&d, line.as_bytes()).await);
    assert!(message.contains(&format!("ours is {PROTOCOL_VERSION}")), "{message}");
    assert!(message.contains(&format!("{}", PROTOCOL_VERSION + 98)), "{message}");
}

#[tokio::test]
async fn relative_archive_path_is_an_error() {
    let d = daemon();
    let message = error_message(
        exchange(
            &d,
            Request::Unlock {
                archive: "rel.7z".into(),
                password: Zeroizing::new(PW.to_string()),
            },
        )
        .await,
    );
    assert!(message.contains("must be absolute"), "{message}");
}

#[tokio::test]
async fn op_without_key_needs_password_then_unlock_resolves_it() {
    let (dir, real) = scratch();
    let archive = real.join("new.7z");
    let source = real.join("a.txt");
    std::fs::write(&source, b"alpha").unwrap();
    let d = daemon_in(&real);
    let add = Request::Add {
        archive: archive.display().to_string(),
        paths: vec![AddPath {
            path: source.display().to_string(),
        }],
        cwd: real.display().to_string(),
        replace: false,
    };
    assert_eq!(
        exchange(&d, add.clone()).await,
        Response::NeedPassword {
            archive: archive.display().to_string(),
            create: true,
            checkout: None,
        }
    );
    assert!(source.exists(), "nothing is deleted before the key is in hand");
    exchange(&d, unlock_request(&archive)).await;
    // With the key in hand the add runs: the archive is created and the source deleted.
    assert_eq!(
        exchange(&d, add).await,
        Response::Ok {
            result: OpResult::Added {
                added: 1,
                replaced: 0,
                unchanged: 0,
                kept: Vec::new(),
                entries: vec![AddedEntry {
                    name: "a.txt".into(),
                    kept_both_of: None
                }],
                more: 0
            }
        }
    );
    assert!(archive.exists());
    assert!(!source.exists());
    drop(dir);
}

#[tokio::test]
async fn rejected_add_path_fails_before_any_password_is_asked() {
    let (dir, real) = scratch();
    let archive = real.join("new.7z");
    let target = real.join("a.txt");
    std::fs::write(&target, b"alpha").unwrap();
    let link = real.join("link.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let d = daemon();
    let add = Request::Add {
        archive: archive.display().to_string(),
        paths: vec![AddPath {
            path: link.display().to_string(),
        }],
        cwd: real.display().to_string(),
        replace: false,
    };
    let message = error_message(exchange(&d, add).await);
    assert!(message.contains("is a symlink"), "{message}");
    assert!(!archive.exists());
    drop(dir);
}

#[tokio::test]
async fn status_answers_while_another_client_is_mid_request() {
    let (dir, real) = scratch();
    let socket = real.join("s.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let d = daemon_with(Box::new(SoPeerCred), Duration::from_secs(30));
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(serve(Arc::clone(&d), listener, async {
        stopped.await.ok();
    }));

    // A client that connects and stalls mid-line must not block anyone else.
    let mut stalled = UnixStream::connect(&socket).await.unwrap();
    stalled.write_all(b"{\"version\":1,").await.unwrap();

    let mut client = UnixStream::connect(&socket).await.unwrap();
    client
        .write_all(encode_line(Request::Status).unwrap().as_bytes())
        .await
        .unwrap();
    let mut out = String::new();
    tokio::time::timeout(Duration::from_secs(5), client.read_to_string(&mut out))
        .await
        .expect("status blocked behind a stalled client")
        .unwrap();
    assert!(matches!(
        decode_line::<Response>(&out).unwrap(),
        Response::Ok {
            result: OpResult::Status(_)
        }
    ));

    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    drop(stalled);
    drop(dir);
}

#[tokio::test]
async fn checkout_asks_for_a_password_then_extracts_and_checkin_removes_it() {
    let (dir, real) = scratch();
    let archive = real.join("box.7z");
    lokr_core::engine::add(
        &archive,
        &lokr_core::engine::ArchiveKey::new(PW).unwrap(),
        vec![lokr_core::engine::NewEntry::File {
            name: "a.txt".into(),
            source: lokr_core::engine::EntrySource::Bytes(b"alpha".to_vec()),
        }],
        ClashRule::Replace,
        &lokr_core::engine::LockDir::new(&real),
        &lokr_core::engine::WriteHooks::none(),
    )
    .unwrap();
    std::fs::create_dir(real.join("run")).unwrap();
    let d = Arc::new(Daemon::new(
        KeyStore::default(),
        own_uid(),
        Box::new(SoPeerCred),
        Duration::from_secs(5),
        real.join("run"),
        NOT_LOCKED,
    ));
    let checkout = Request::Checkout {
        archive: archive.display().to_string(),
        duration: Some("5m".into()),
    };
    assert_eq!(
        exchange(&d, checkout.clone()).await,
        Response::NeedPassword {
            archive: archive.display().to_string(),
            create: false,
            checkout: None,
        }
    );
    exchange(&d, unlock_request(&archive)).await;
    let Response::Ok {
        result: OpResult::CheckedOut { id, dir: co_dir, .. },
    } = exchange(&d, checkout).await
    else {
        panic!("expected a checkout");
    };
    assert_eq!(std::fs::read(PathBuf::from(&co_dir).join("a.txt")).unwrap(), b"alpha");

    let response = exchange(
        &d,
        Request::Checkin {
            id_or_archive: id.clone(),
            prune: false,
        },
    )
    .await;
    assert_eq!(
        response,
        Response::Ok {
            result: OpResult::CheckedIn {
                id,
                archive: archive.display().to_string(),
                written: 0,
                saved_as: Vec::new(),
                deleted: Vec::new(),
                deleted_more: 0,
                deleted_unknown: false,
                pruned: 0,
            }
        }
    );
    assert!(!PathBuf::from(co_dir).exists());
    drop(dir);
}

/// A deletion-only `checkin --prune` by archive on a cold key: the id is resolved before the
/// password exchange and named in the `NeedPassword`; the resend by that id prunes. A plain checkin
/// of a finished checkout is still checked in; a prune of one is an error.
#[tokio::test]
async fn a_cold_key_prune_by_archive_names_the_checkout_then_prunes_on_the_resend() {
    let (dir, real) = scratch();
    let archive = real.join("box.7z");
    let file = |name: &str, bytes: &[u8]| lokr_core::engine::NewEntry::File {
        name: name.into(),
        source: lokr_core::engine::EntrySource::Bytes(bytes.to_vec()),
    };
    lokr_core::engine::add(
        &archive,
        &lokr_core::engine::ArchiveKey::new(PW).unwrap(),
        vec![file("a.txt", b"alpha"), file("one.log", b"log")],
        ClashRule::Replace,
        &lokr_core::engine::LockDir::new(&real),
        &lokr_core::engine::WriteHooks::none(),
    )
    .unwrap();
    std::fs::create_dir(real.join("run")).unwrap();
    let d = Arc::new(Daemon::new(
        KeyStore::default(),
        own_uid(),
        Box::new(SoPeerCred),
        Duration::from_secs(5),
        real.join("run"),
        NOT_LOCKED,
    ));
    exchange(&d, unlock_request(&archive)).await;
    let Response::Ok {
        result: OpResult::CheckedOut { id, dir: co_dir, .. },
    } = exchange(
        &d,
        Request::Checkout {
            archive: archive.display().to_string(),
            duration: Some("5m".into()),
        },
    )
    .await
    else {
        panic!("expected a checkout");
    };
    std::fs::remove_file(PathBuf::from(&co_dir).join("one.log")).unwrap();
    exchange(
        &d,
        Request::Lock {
            archive: None,
            all: true,
        },
    )
    .await;
    let checkin = |id_or_archive: String| Request::Checkin {
        id_or_archive,
        prune: true,
    };

    assert_eq!(
        exchange(&d, checkin(archive.display().to_string())).await,
        Response::NeedPassword {
            archive: archive.display().to_string(),
            create: false,
            checkout: Some(id.clone()),
        }
    );
    exchange(&d, unlock_request(&archive)).await;
    assert_eq!(
        exchange(&d, checkin(id.clone())).await,
        Response::Ok {
            result: OpResult::CheckedIn {
                id: id.clone(),
                archive: archive.display().to_string(),
                written: 0,
                saved_as: Vec::new(),
                deleted: vec!["one.log".into()],
                deleted_more: 0,
                deleted_unknown: false,
                pruned: 1,
            }
        }
    );
    let names: Vec<String> = lokr_core::engine::open(&archive, &lokr_core::engine::ArchiveKey::new(PW).unwrap())
        .unwrap()
        .entries()
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, ["a.txt"]);

    let again = error_message(exchange(&d, checkin(id.clone())).await);
    assert_eq!(again, format!("checkout {id} is already checked in; pruned nothing"));
    assert!(matches!(
        exchange(
            &d,
            Request::Checkin {
                id_or_archive: id,
                prune: false,
            },
        )
        .await,
        Response::Ok {
            result: OpResult::CheckedIn { pruned: 0, .. }
        }
    ));
    drop(dir);
}

#[tokio::test]
async fn checkout_of_a_missing_archive_or_bad_duration_fails_before_a_password() {
    let (dir, real) = scratch();
    let d = daemon();
    let missing = error_message(
        exchange(
            &d,
            Request::Checkout {
                archive: real.join("none.7z").display().to_string(),
                duration: None,
            },
        )
        .await,
    );
    assert!(missing.contains("no archive at"), "{missing}");
    let bad = error_message(
        exchange(
            &d,
            Request::Checkout {
                archive: real.join("none.7z").display().to_string(),
                duration: Some("0s".into()),
            },
        )
        .await,
    );
    assert!(bad.contains("longer than zero"), "{bad}");
    drop(dir);
}

#[tokio::test]
async fn checkin_of_an_unknown_id_is_an_error() {
    let d = daemon();
    let message = error_message(
        exchange(
            &d,
            Request::Checkin {
                id_or_archive: "0123abcd".into(),
                prune: false,
            },
        )
        .await,
    );
    assert_eq!(message, "no checkout 0123abcd");
    let message = error_message(
        exchange(
            &d,
            Request::Checkin {
                id_or_archive: "../x".into(),
                prune: true,
            },
        )
        .await,
    );
    assert!(message.contains("malformed checkout id"), "{message}");
}

#[tokio::test]
async fn merge_asks_for_each_archive_once_then_merges() {
    let (dir, real) = scratch();
    let make = |name: &str, password: &str, entry: &str| {
        let path = real.join(name);
        let file = lokr_core::engine::NewEntry::File {
            name: entry.to_string(),
            source: lokr_core::engine::EntrySource::Bytes(entry.as_bytes().to_vec()),
        };
        lokr_core::engine::add(
            &path,
            &lokr_core::engine::ArchiveKey::new(password).unwrap(),
            vec![file],
            ClashRule::Replace,
            &lokr_core::engine::LockDir::new(&real),
            &WriteHooks::none(),
        )
        .unwrap();
        path
    };
    let src = make("src.7z", "source-password", "b.txt");
    let dst = make("dst.7z", PW, "a.txt");
    crate::instance::prepare_runtime_dir(&real.join("run"), own_uid()).unwrap();
    let d = Arc::new(Daemon::new(
        KeyStore::default(),
        own_uid(),
        Box::new(SoPeerCred),
        Duration::from_secs(5),
        // lokr's runtime dir beside the archives, never above them: an archive under it is refused.
        real.join("run"),
        NOT_LOCKED,
    ));
    let merge = Request::Merge {
        src: src.display().to_string(),
        dst: dst.display().to_string(),
    };
    let need = |archive: &PathBuf| Response::NeedPassword {
        archive: archive.display().to_string(),
        create: false,
        checkout: None,
    };
    assert_eq!(exchange(&d, merge.clone()).await, need(&src));
    exchange(
        &d,
        Request::Unlock {
            archive: src.display().to_string(),
            password: Zeroizing::new("source-password".to_string()),
        },
    )
    .await;
    assert_eq!(exchange(&d, merge.clone()).await, need(&dst));
    exchange(&d, unlock_request(&dst)).await;
    assert_eq!(
        exchange(&d, merge).await,
        Response::Ok {
            result: OpResult::Merged {
                added: 1,
                deduped: 0,
                renamed: Vec::new(),
                kept: None,
            }
        }
    );
    assert!(!src.exists(), "SRC is deleted once DST holds every entry");
    assert_eq!(std::fs::read_dir(real.join("run/merge")).unwrap().count(), 0);
    drop(dir);
}

/// A live checkout of SRC refuses the merge with rm's words, before any write: SRC and DST are
/// byte-identical afterwards and SRC's checkout is still live.
#[tokio::test]
async fn merge_refuses_a_checked_out_src() {
    let (dir, real) = scratch();
    let (src, dst) = (real.join("src.7z"), real.join("dst.7z"));
    make_archive(&src, &["a.txt"]);
    make_archive(&dst, &["b.txt"]);
    let (src_before, dst_before) = (std::fs::read(&src).unwrap(), std::fs::read(&dst).unwrap());
    let d = daemon_in(&real);
    exchange(&d, unlock_request(&src)).await;
    exchange(&d, unlock_request(&dst)).await;
    let Response::Ok {
        result: OpResult::CheckedOut { id, .. },
    } = exchange(
        &d,
        Request::Checkout {
            archive: src.display().to_string(),
            duration: Some("5m".into()),
        },
    )
    .await
    else {
        panic!("expected a checkout");
    };

    let message = error_message(
        exchange(
            &d,
            Request::Merge {
                src: src.display().to_string(),
                dst: dst.display().to_string(),
            },
        )
        .await,
    );
    assert_eq!(
        message,
        format!("{} has a live checkout ({id}); check it in first", src.display())
    );
    assert_eq!(std::fs::read(&src).unwrap(), src_before, "SRC changed");
    assert_eq!(std::fs::read(&dst).unwrap(), dst_before, "DST changed");
    assert!(
        d.checkouts.live_of(&src).unwrap().contains(&id),
        "the checkout was lost"
    );
    drop(dir);
}

#[tokio::test]
async fn merge_into_itself_or_a_missing_archive_fails_before_a_password() {
    let (dir, real) = scratch();
    let d = daemon();
    let same = error_message(
        exchange(
            &d,
            Request::Merge {
                src: real.join("x.7z").display().to_string(),
                dst: real.join(".").join("x.7z").display().to_string(),
            },
        )
        .await,
    );
    assert!(same.contains("into itself"), "{same}");
    let missing = error_message(
        exchange(
            &d,
            Request::Merge {
                src: real.join("none.7z").display().to_string(),
                dst: real.join("dst.7z").display().to_string(),
            },
        )
        .await,
    );
    assert!(missing.contains("no archive at"), "{missing}");
    drop(dir);
}

fn make_archive(path: &std::path::Path, entries: &[&str]) {
    let entries = entries
        .iter()
        .map(|name| lokr_core::engine::NewEntry::File {
            name: name.to_string(),
            source: lokr_core::engine::EntrySource::Bytes(name.as_bytes().to_vec()),
        })
        .collect();
    lokr_core::engine::add(
        path,
        &lokr_core::engine::ArchiveKey::new(PW).unwrap(),
        entries,
        ClashRule::Replace,
        &lokr_core::engine::LockDir::new(path.parent().unwrap()),
        &WriteHooks::none(),
    )
    .unwrap();
}

fn remove_request(archive: &std::path::Path, names: &[&str], glob: bool) -> Request {
    Request::Remove {
        archive: archive.display().to_string(),
        names: names.iter().map(|s| s.to_string()).collect(),
        glob,
    }
}

#[tokio::test]
async fn remove_asks_for_a_password_then_removes_and_lists() {
    let (dir, real) = scratch();
    let archive = real.join("box.7z");
    make_archive(&archive, &["docs/a.txt", "docs/b.txt", "keep.txt"]);
    let d = daemon_in(&real);
    let rm = remove_request(&archive, &["docs"], false);
    assert_eq!(
        exchange(&d, rm.clone()).await,
        Response::NeedPassword {
            archive: archive.display().to_string(),
            create: false,
            checkout: None,
        }
    );
    exchange(&d, unlock_request(&archive)).await;
    assert_eq!(
        exchange(&d, rm.clone()).await,
        Response::Ok {
            result: OpResult::Removed {
                removed: 2,
                names: vec!["docs/a.txt".into(), "docs/b.txt".into()],
                more: 0,
            }
        }
    );
    let message = error_message(exchange(&d, rm).await);
    assert_eq!(message, format!("docs matches no entry in {}", archive.display()));
    drop(dir);
}

#[tokio::test]
async fn remove_refusals_that_need_no_key_come_before_a_password() {
    let (dir, real) = scratch();
    let d = daemon();
    let missing = real.join("none.7z");
    let message = error_message(exchange(&d, remove_request(&missing, &["a"], false)).await);
    assert_eq!(message, format!("no archive at {}", missing.display()));

    let archive = real.join("box.7z");
    make_archive(&archive, &["a.txt"]);
    let message = error_message(exchange(&d, remove_request(&archive, &["a/../b"], false)).await);
    assert_eq!(message, "a/../b is not a valid entry name: it has a `..` segment");

    let plain = real.join("plain.7z");
    let mut writer = sevenz_rust2::ArchiveWriter::create(&plain).unwrap();
    writer
        .push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("a.txt"), Some(&b"alpha"[..]))
        .unwrap();
    writer.finish().unwrap();
    let message = error_message(exchange(&d, remove_request(&plain, &["a.txt"], false)).await);
    assert_eq!(
        message,
        format!("{} has a plaintext header; lokr does not write to it", plain.display())
    );
    assert!(unlocked(&d).is_empty(), "no refusal asked for a key");
    drop(dir);
}

/// Implementation audit round 1, W2: `ls` and `get` refuse a plaintext-header archive before the
/// key, as `rm` does, so a cold cache never asks for a password for an archive that is then
/// refused.
#[tokio::test]
async fn list_and_get_refuse_a_plaintext_header_before_a_password() {
    let (dir, real) = scratch();
    let d = daemon();
    let plain = real.join("plain.7z");
    let mut writer = sevenz_rust2::ArchiveWriter::create(&plain).unwrap();
    writer
        .push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("a.txt"), Some(&b"alpha"[..]))
        .unwrap();
    writer.finish().unwrap();
    let refused = format!(
        "{} is refused by the archive policy: its header is not encrypted",
        plain.display()
    );
    let list = Request::List {
        archive: plain.display().to_string(),
    };
    assert_eq!(error_message(exchange(&d, list).await), refused);
    let get = Request::Get {
        archive: plain.display().to_string(),
        names: vec!["a.txt".into()],
        dir: real.display().to_string(),
    };
    assert_eq!(error_message(exchange(&d, get).await), refused);
    assert!(!real.join("a.txt").exists());
    assert!(unlocked(&d).is_empty(), "no refusal asked for a key");
    drop(dir);
}

#[test]
fn request_subject_names_kind_and_archive_never_a_password() {
    let unlock = Request::Unlock {
        archive: "/a.7z".into(),
        password: Zeroizing::new("hunter2-secret".to_string()),
    };
    assert_eq!(request_subject(&unlock), "unlock /a.7z");
    assert_eq!(
        request_subject(&remove_request(std::path::Path::new("/b.7z"), &["x"], true)),
        "rm /b.7z"
    );
    assert_eq!(
        request_subject(&Request::Merge {
            src: "/s.7z".into(),
            dst: "/d.7z".into()
        }),
        "merge /s.7z into /d.7z"
    );
    assert_eq!(
        request_subject(&Request::Checkin {
            id_or_archive: "0123abcd".into(),
            prune: false,
        }),
        "checkin 0123abcd"
    );
    assert_eq!(
        request_subject(&Request::Checkin {
            id_or_archive: "/a.7z".into(),
            prune: true,
        }),
        "checkin --prune /a.7z"
    );
    assert_eq!(
        request_subject(&Request::Lock {
            archive: Some("/a.7z".into()),
            all: false
        }),
        "lock /a.7z"
    );
    assert_eq!(
        request_subject(&Request::Lock {
            archive: None,
            all: true
        }),
        "lock --all"
    );
    assert_eq!(request_subject(&Request::Status), "status");
    assert_eq!(
        error_log_line("rm /b.7z", "x matches no entry in /b.7z"),
        "rm /b.7z failed: x matches no entry in /b.7z"
    );
}

fn locked(response: Response) -> Vec<String> {
    match response {
        Response::Ok {
            result: OpResult::Locked { archives },
        } => archives,
        other => panic!("expected Locked, got {other:?}"),
    }
}

/// `lock <archive>` names the archive and marks it whether or not a key was cached; `--all`
/// names only the identities whose keys it dropped; both or neither is refused.
#[tokio::test]
async fn lock_drops_keys_and_marks_identities() {
    let (dir, real) = scratch();
    let d = daemon();
    let (a, b) = (real.join("a.7z"), real.join("b.7z"));
    for archive in [&a, &b] {
        assert!(matches!(
            exchange(&d, unlock_request(archive)).await,
            Response::Ok { .. }
        ));
    }
    let one = Request::Lock {
        archive: Some(a.display().to_string()),
        all: false,
    };
    assert_eq!(locked(exchange(&d, one.clone()).await), vec![a.display().to_string()]);
    assert_eq!(unlocked(&d), vec![b.clone()]);
    assert_eq!(
        locked(exchange(&d, one).await),
        vec![a.display().to_string()],
        "a second lock of the same archive still succeeds"
    );
    assert!(lock_keys(&d.keys).unwrap().is_locked(&a));

    let all = Request::Lock {
        archive: None,
        all: true,
    };
    assert_eq!(locked(exchange(&d, all.clone()).await), vec![b.display().to_string()]);
    assert!(unlocked(&d).is_empty());
    assert!(locked(exchange(&d, all).await).is_empty(), "nothing left to lock");

    for (archive, all) in [(Some(a.display().to_string()), true), (None, false)] {
        let message = error_message(exchange(&d, Request::Lock { archive, all }).await);
        assert_eq!(message, "lock takes an archive or --all, not both and not neither");
    }
    drop(dir);
}

const NEW_PW: &str = "server-test-new-password";

fn ready_request(archive: &std::path::Path) -> Request {
    Request::Ready {
        archive: archive.display().to_string(),
    }
}

fn passwd_request(archive: &std::path::Path, new_password: &str) -> Request {
    Request::Passwd {
        archive: archive.display().to_string(),
        new_password: Zeroizing::new(new_password.to_string()),
    }
}

fn opens_with(archive: &std::path::Path, password: &str) -> bool {
    engine::open(archive, &ArchiveKey::new(password).unwrap()).is_ok()
}

/// The cached key's password, checked by opening the archive with it.
fn cached_opens(daemon: &Daemon, archive: &std::path::Path) -> bool {
    let key = lock_keys(&daemon.keys)
        .unwrap()
        .key(archive)
        .unwrap()
        .expect("a cached key");
    engine::open(archive, &key).is_ok()
}

/// `ready` asks for the password of an archive with no key, and answers `Ready` once one is
/// cached; `passwd` then re-encrypts it and replaces only its key: another archive that shared the
/// old password keeps it.
#[tokio::test]
async fn ready_then_passwd_rekeys_and_replaces_only_this_archives_key() {
    let (dir, real) = scratch();
    let (archive, sibling) = (real.join("box.7z"), real.join("sibling.7z"));
    make_archive(&archive, &["a.txt", "docs/b.txt"]);
    make_archive(&sibling, &["s.txt"]);
    let d = daemon_in(&real);
    assert_eq!(
        exchange(&d, ready_request(&archive)).await,
        Response::NeedPassword {
            archive: archive.display().to_string(),
            create: false,
            checkout: None,
        }
    );
    exchange(&d, unlock_request(&archive)).await;
    exchange(&d, unlock_request(&sibling)).await;
    assert_eq!(
        exchange(&d, ready_request(&archive)).await,
        Response::Ok {
            result: OpResult::Ready
        }
    );
    assert_eq!(
        exchange(&d, passwd_request(&archive, NEW_PW)).await,
        Response::Ok {
            result: OpResult::Rekeyed
        }
    );
    assert!(opens_with(&archive, NEW_PW) && !opens_with(&archive, PW));
    assert!(cached_opens(&d, &archive), "the new key is cached for the archive");
    assert!(cached_opens(&d, &sibling), "the sibling keeps the old key");
    assert!(opens_with(&sibling, PW));
    let staging = real.join("run").join(crate::merge::MERGE_STAGING_DIR);
    assert_eq!(std::fs::read_dir(staging).unwrap().count(), 0, "staging left behind");
    drop(dir);
}

/// A key a `lock` dropped after `ready` is `NeedPassword`, and nothing is written.
#[tokio::test]
async fn passwd_without_a_key_needs_a_password_and_writes_nothing() {
    let (dir, real) = scratch();
    let archive = real.join("box.7z");
    make_archive(&archive, &["a.txt"]);
    let before = std::fs::read(&archive).unwrap();
    let d = daemon_in(&real);
    assert_eq!(
        exchange(&d, passwd_request(&archive, NEW_PW)).await,
        Response::NeedPassword {
            archive: archive.display().to_string(),
            create: false,
            checkout: None,
        }
    );
    assert_eq!(std::fs::read(&archive).unwrap(), before);
    drop(dir);
}

/// Phase 8 (Codex's addition): a publish that fails leaves the old archive, and the cache still
/// holds the old key for it.
#[tokio::test]
async fn a_failed_passwd_publish_keeps_the_old_archive_and_the_old_key() {
    let (dir, real) = scratch();
    let archive = real.join("box.7z");
    make_archive(&archive, &["a.txt"]);
    let before = std::fs::read(&archive).unwrap();
    let runtime_dir = real.join("run");
    crate::instance::prepare_runtime_dir(&runtime_dir, own_uid()).unwrap();
    let hooks = RekeyHooks {
        write: WriteHooks {
            before_rename: Some(Box::new(|_| Err(io::Error::other("injected publish failure")))),
            ..WriteHooks::none()
        },
        ..RekeyHooks::none()
    };
    let d = Arc::new(
        Daemon::new(
            KeyStore::default(),
            own_uid(),
            Box::new(SoPeerCred),
            Duration::from_secs(5),
            runtime_dir,
            NOT_LOCKED,
        )
        .with_rekey_hooks(hooks),
    );
    exchange(&d, unlock_request(&archive)).await;
    let message = error_message(exchange(&d, passwd_request(&archive, NEW_PW)).await);
    assert!(
        message.contains("not published") && message.contains("injected publish failure"),
        "{message}"
    );
    assert_eq!(std::fs::read(&archive).unwrap(), before, "the archive changed");
    assert!(opens_with(&archive, PW));
    assert!(cached_opens(&d, &archive), "the cache lost the old key");
    drop(dir);
}

/// Refused while the archive has a live checkout, the same rule as `rm`; and an empty new
/// password, a missing archive and a plaintext header are refused before any key.
#[tokio::test]
async fn passwd_refusals() {
    let (dir, real) = scratch();
    let archive = real.join("box.7z");
    make_archive(&archive, &["a.txt"]);
    let before = std::fs::read(&archive).unwrap();
    let d = daemon_in(&real);
    exchange(&d, unlock_request(&archive)).await;

    let message = error_message(exchange(&d, passwd_request(&archive, "")).await);
    assert_eq!(message, "an archive password must not be empty");

    let missing = real.join("none.7z");
    let message = error_message(exchange(&d, ready_request(&missing)).await);
    assert_eq!(message, format!("no archive at {}", missing.display()));
    let message = error_message(exchange(&d, passwd_request(&missing, NEW_PW)).await);
    assert_eq!(message, format!("no archive at {}", missing.display()));

    let plain = real.join("plain.7z");
    let mut writer = sevenz_rust2::ArchiveWriter::create(&plain).unwrap();
    writer
        .push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("a.txt"), Some(&b"alpha"[..]))
        .unwrap();
    writer.finish().unwrap();
    let message = error_message(exchange(&d, ready_request(&plain)).await);
    assert!(message.contains("its header is not encrypted"), "{message}");

    let Response::Ok {
        result: OpResult::CheckedOut { id, .. },
    } = exchange(
        &d,
        Request::Checkout {
            archive: archive.display().to_string(),
            duration: Some("5m".into()),
        },
    )
    .await
    else {
        panic!("expected a checkout");
    };
    let message = error_message(exchange(&d, passwd_request(&archive, NEW_PW)).await);
    assert_eq!(
        message,
        format!("{} has a live checkout ({id}); check it in first", archive.display())
    );
    assert_eq!(std::fs::read(&archive).unwrap(), before);
    assert!(cached_opens(&d, &archive));
    drop(dir);
}

#[test]
fn passwd_subject_and_log_line_never_carry_the_new_password() {
    let request = passwd_request(std::path::Path::new("/a.7z"), "hunter2-new-secret");
    assert_eq!(request_subject(&request), "passwd /a.7z");
    let line = request_log_line(&request);
    assert!(!line.contains("hunter2-new-secret"), "{line}");
    assert!(line.contains("new_password: <redacted>"), "{line}");
    assert_eq!(
        request_subject(&ready_request(std::path::Path::new("/a.7z"))),
        "ready /a.7z"
    );
}

/// Two rendezvous for a thread held inside a custody hook: `reached` once the hook runs, then
/// it waits for `release`. Only the first call waits, so a retry runs through.
struct Hold {
    reached: Arc<std::sync::Barrier>,
    release: Arc<std::sync::Barrier>,
    first: std::sync::atomic::AtomicBool,
}

impl Hold {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            reached: Arc::new(std::sync::Barrier::new(2)),
            release: Arc::new(std::sync::Barrier::new(2)),
            first: std::sync::atomic::AtomicBool::new(true),
        })
    }

    fn hook(&self) {
        if self.first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.reached.wait();
            self.release.wait();
        }
    }

    async fn wait_reached(self: &Arc<Self>) {
        let reached = Arc::clone(&self.reached);
        tokio::task::spawn_blocking(move || reached.wait()).await.unwrap();
    }

    async fn release(self: &Arc<Self>) {
        let release = Arc::clone(&self.release);
        tokio::task::spawn_blocking(move || release.wait()).await.unwrap();
    }
}

/// Staff-engineer audit, P1 (Phase 8): an `unlock` that checked the old password against the
/// archive before `passwd` published must not cache it after `passwd` cached the new key. The
/// unlock checks again and fails, and the cache keeps the key that opens the archive.
#[tokio::test]
async fn an_unlock_that_checked_the_old_password_before_passwd_does_not_cache_it() {
    let (dir, real) = scratch();
    let archive = real.join("box.7z");
    make_archive(&archive, &["a.txt"]);
    let d = daemon_in(&real);
    exchange(&d, unlock_request(&archive)).await;

    let hold = Hold::new();
    let unlocking = {
        let (keys, archive, hold) = (Arc::clone(&d.keys), archive.clone(), Arc::clone(&hold));
        std::thread::spawn(move || custody::unlock_with(&keys, &archive, PW, &|| hold.hook()))
    };
    hold.wait_reached().await;
    assert_eq!(
        exchange(&d, passwd_request(&archive, NEW_PW)).await,
        Response::Ok {
            result: OpResult::Rekeyed
        }
    );
    hold.release().await;
    let unlocked = tokio::task::spawn_blocking(move || unlocking.join().unwrap())
        .await
        .unwrap();
    assert!(unlocked.is_err(), "the stale unlock succeeded: {unlocked:?}");
    assert!(cached_opens(&d, &archive), "the cache holds the old password");
    drop(dir);
}

/// An `unlock` that checked its password before a `lokr lock --all` ran must not cache it after:
/// the lock was ordered after the check began, so the key stays dropped.
#[tokio::test]
async fn an_unlock_paused_across_lock_all_is_refused_and_caches_nothing() {
    let (dir, real) = scratch();
    let archive = real.join("box.7z");
    make_archive(&archive, &["a.txt"]);
    let d = daemon_in(&real);

    let hold = Hold::new();
    let unlocking = {
        let (keys, archive, hold) = (Arc::clone(&d.keys), archive.clone(), Arc::clone(&hold));
        std::thread::spawn(move || custody::unlock_with(&keys, &archive, PW, &|| hold.hook()))
    };
    hold.wait_reached().await;
    let lock_all = Request::Lock {
        archive: None,
        all: true,
    };
    assert!(matches!(exchange(&d, lock_all).await, Response::Ok { .. }));
    hold.release().await;
    let unlocked = tokio::task::spawn_blocking(move || unlocking.join().unwrap())
        .await
        .unwrap();
    assert!(
        unlocked.is_err(),
        "the unlock overtaken by lock --all succeeded: {unlocked:?}"
    );
    assert!(
        lock_keys(&d.keys).unwrap().key(&archive).unwrap().is_none(),
        "a key is cached"
    );
    drop(dir);
}

/// Staff-engineer audit, P1 (Phase 8): a probe that opened the archive with a sibling's key
/// before `passwd` published must not cache that key after `passwd` cached the new one. It
/// resolves again and returns the new key.
#[tokio::test]
async fn a_probe_that_opened_the_archive_before_passwd_does_not_cache_the_old_key() {
    let (dir, real) = scratch();
    let (archive, sibling) = (real.join("box.7z"), real.join("sibling.7z"));
    make_archive(&archive, &["a.txt"]);
    make_archive(&sibling, &["s.txt"]);
    let d = daemon_in(&real);
    exchange(&d, unlock_request(&sibling)).await;

    let hold = Hold::new();
    let probing = {
        let (keys, archive, hold) = (Arc::clone(&d.keys), archive.clone(), Arc::clone(&hold));
        std::thread::spawn(move || custody::resolve_key_with(&keys, &archive, &|| hold.hook()))
    };
    hold.wait_reached().await;
    assert_eq!(
        exchange(&d, passwd_request(&archive, NEW_PW)).await,
        Response::Ok {
            result: OpResult::Rekeyed
        }
    );
    hold.release().await;
    let resolved = tokio::task::spawn_blocking(move || probing.join().unwrap())
        .await
        .unwrap()
        .unwrap();
    let KeyResolution::Ready(key) = resolved else {
        panic!("expected a key, got {resolved:?}");
    };
    assert!(engine::open(&archive, &key).is_ok(), "the probe returned the old key");
    assert!(cached_opens(&d, &archive), "the cache holds the old key");
    assert!(cached_opens(&d, &sibling), "the sibling keeps its key");
    drop(dir);
}

/// Staff-engineer audit, P1 (Phase 8): `lock` ran while `passwd` was staging, so `passwd`
/// publishes and caches no key. An unlock that checked the old password after the lock and
/// before the publish must still not cache it: the rekey moves the key version even when it
/// caches nothing.
#[tokio::test]
async fn an_unlock_across_a_passwd_that_cached_nothing_does_not_cache_the_old_password() {
    let (dir, real) = scratch();
    let archive = real.join("box.7z");
    make_archive(&archive, &["a.txt"]);
    let runtime_dir = real.join("run");
    crate::instance::prepare_runtime_dir(&runtime_dir, own_uid()).unwrap();
    let staged = Hold::new();
    let hooks = RekeyHooks {
        after_staged: Some(Box::new({
            let staged = Arc::clone(&staged);
            move |_: &std::path::Path| {
                staged.hook();
                Ok(())
            }
        })),
        ..RekeyHooks::none()
    };
    let d = Arc::new(
        Daemon::new(
            KeyStore::default(),
            own_uid(),
            Box::new(SoPeerCred),
            Duration::from_secs(5),
            runtime_dir,
            NOT_LOCKED,
        )
        .with_rekey_hooks(hooks),
    );
    exchange(&d, unlock_request(&archive)).await;
    let passwd = tokio::spawn({
        let (d, archive) = (Arc::clone(&d), archive.clone());
        async move { exchange(&d, passwd_request(&archive, NEW_PW)).await }
    });
    staged.wait_reached().await;
    let lock = Request::Lock {
        archive: Some(archive.display().to_string()),
        all: false,
    };
    assert!(matches!(exchange(&d, lock).await, Response::Ok { .. }));

    let checked = Hold::new();
    let unlocking = {
        let (keys, archive, checked) = (Arc::clone(&d.keys), archive.clone(), Arc::clone(&checked));
        std::thread::spawn(move || custody::unlock_with(&keys, &archive, PW, &|| checked.hook()))
    };
    checked.wait_reached().await;
    staged.release().await;
    assert_eq!(
        passwd.await.unwrap(),
        Response::Ok {
            result: OpResult::Rekeyed
        }
    );
    assert!(opens_with(&archive, NEW_PW));
    checked.release().await;
    let unlocked = tokio::task::spawn_blocking(move || unlocking.join().unwrap())
        .await
        .unwrap();
    assert!(unlocked.is_err(), "the stale unlock succeeded: {unlocked:?}");
    let mut store = lock_keys(&d.keys).unwrap();
    assert!(store.key(&archive).unwrap().is_none(), "a key is cached");
    assert!(store.is_locked(&archive), "the lock mark was cleared");
    drop(store);
    drop(dir);
}

/// Implementation audit round 3, item 2: a `passwd` whose key idles out mid-rekey, then a
/// `lock --all` (which marks only the keys it finds, so not this archive), must not cache the new
/// key after the lock: the lock generation moved since `passwd` began.
#[tokio::test]
async fn a_passwd_whose_key_idled_out_before_a_lock_all_caches_no_new_key() {
    let (dir, real) = scratch();
    let archive = real.join("box.7z");
    make_archive(&archive, &["a.txt"]);
    let runtime_dir = real.join("run");
    crate::instance::prepare_runtime_dir(&runtime_dir, own_uid()).unwrap();
    let staged = Hold::new();
    let hooks = RekeyHooks {
        after_staged: Some(Box::new({
            let staged = Arc::clone(&staged);
            move |_: &std::path::Path| {
                staged.hook();
                Ok(())
            }
        })),
        ..RekeyHooks::none()
    };
    let d = Arc::new(
        Daemon::new(
            KeyStore::default(),
            own_uid(),
            Box::new(SoPeerCred),
            Duration::from_secs(5),
            runtime_dir,
            NOT_LOCKED,
        )
        .with_rekey_hooks(hooks),
    );
    exchange(&d, unlock_request(&archive)).await;
    let passwd = tokio::spawn({
        let (d, archive) = (Arc::clone(&d), archive.clone());
        async move { exchange(&d, passwd_request(&archive, NEW_PW)).await }
    });
    staged.wait_reached().await;
    let idled = lock_keys(&d.keys)
        .unwrap()
        .expire_idle(Duration::ZERO, &std::collections::BTreeSet::new());
    if idled != std::slice::from_ref(&archive) {
        // Free the parked passwd first: a panic with it parked hangs the runtime's shutdown.
        staged.release().await;
        panic!("the key did not idle out: {idled:?}");
    }
    let lock_all = Request::Lock {
        archive: None,
        all: true,
    };
    assert!(matches!(exchange(&d, lock_all).await, Response::Ok { .. }));
    assert!(
        !lock_keys(&d.keys).unwrap().is_locked(&archive),
        "lock --all marked a keyless archive, so this test no longer covers the gap"
    );
    staged.release().await;
    assert_eq!(
        passwd.await.unwrap(),
        Response::Ok {
            result: OpResult::Rekeyed
        }
    );
    assert!(opens_with(&archive, NEW_PW));
    assert!(
        lock_keys(&d.keys).unwrap().key(&archive).unwrap().is_none(),
        "the new key was cached after lock --all"
    );
    drop(dir);
}

/// The operand check refuses a symlink and a non-regular file, passes a missing path on to the
/// `no archive at` check, and names any other stat error.
#[test]
fn unmergeable_operand_is_refused_by_kind() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("a.7z");
    std::fs::write(&archive, b"7z").unwrap();
    refuse_unmergeable_operand(&archive, "SRC").unwrap();
    refuse_unmergeable_operand(&dir.path().join("missing.7z"), "SRC").unwrap();

    let link = dir.path().join("link.7z");
    std::os::unix::fs::symlink(&archive, &link).unwrap();
    let err = format!("{:#}", refuse_unmergeable_operand(&link, "SRC").unwrap_err());
    assert!(
        err.contains("(SRC) is a symlink; lokr merges only regular archive files"),
        "{err}"
    );

    let err = format!("{:#}", refuse_unmergeable_operand(dir.path(), "DST").unwrap_err());
    assert!(err.contains("(DST) is not a regular file"), "{err}");

    let err = format!(
        "{:#}",
        refuse_unmergeable_operand(&archive.join("x.7z"), "DST").unwrap_err()
    );
    assert!(err.starts_with("cannot stat "), "{err}");
}
