//! Phase 7 end to end: the daemon's folder watchers against a real `lokr-daemon`.
//!
//! Each test writes a config with a short debounce and waits on observable outcomes (sources
//! gone, archive contents, the daemon's batch log lines) under a deadline, never on a fixed
//! sleep. The rescan test drives the watcher through `LOKR_TEST_WATCH_SEAM`, compiled in only
//! through this package's `test-seams` dev-dependency. Every daemon is reaped on drop.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{Daemon, Env, text};
use lokr_core::digest::Sha256Digest;
use lokr_core::engine::{self, ArchiveKey};

const PASSWORD: &str = "Lantern-Moss-5521-watch";
const WATCH_SEAM_ENV: &str = "LOKR_TEST_WATCH_SEAM";
const DEBOUNCE: Duration = Duration::from_millis(400);
const WAIT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(20);

struct Watched {
    env: Env,
    inbox: PathBuf,
}

impl Watched {
    /// An `inbox/` watch dir archiving `patterns` into `inbox/box.7z` after `debounce`.
    fn new(patterns: &[&str], debounce: Duration) -> Self {
        let env = Env::new();
        let inbox = env.work().join("inbox");
        fs::create_dir_all(&inbox).expect("mkdir inbox");
        let watched = Self { env, inbox };
        watched.write_config(&[(&watched.inbox, patterns, debounce)]);
        watched
    }

    fn write_config(&self, entries: &[(&Path, &[&str], Duration)]) {
        let mut yaml = String::from("watch:\n");
        for (path, patterns, debounce) in entries {
            let patterns: Vec<String> = patterns.iter().map(|p| format!("{p:?}")).collect();
            yaml.push_str(&format!(
                "  - path: {}\n    patterns: [{}]\n    archive: box.7z\n    debounce: {}ms\n",
                path.display(),
                patterns.join(", "),
                debounce.as_millis()
            ));
        }
        let dir = self.env.root().join("config/lokr");
        fs::create_dir_all(&dir).expect("mkdir config");
        fs::write(dir.join("lokr.yml"), yaml).expect("write config");
    }

    fn archive(&self) -> PathBuf {
        self.inbox.join("box.7z")
    }

    fn file(&self, name: &str) -> PathBuf {
        self.inbox.join(name)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.file(name);
        fs::write(&path, bytes).expect("write");
        path
    }

    fn unlock(&self) {
        let out = self.env.lokr(
            &["--password-stdin", "unlock", &self.archive().display().to_string()],
            &format!("{PASSWORD}\n{PASSWORD}\n"),
        );
        assert!(out.status.success(), "unlock: {}", text(&out.stderr));
    }

    fn start(&self) -> Daemon {
        self.env.start_daemon()
    }

    fn log(&self) -> String {
        text(&fs::read(self.env.root().join("data/lokr/logs/lokr-daemon.log")).unwrap_or_default())
    }

    /// The daemon's `watch <inbox>: batch of N ...` lines: one per `add`.
    fn batches(&self) -> Vec<String> {
        let marker = format!("watch {}: batch of ", self.inbox.display());
        self.log()
            .lines()
            .filter(|l| l.contains(&marker))
            .map(String::from)
            .collect()
    }

    fn count(&self, needle: &str) -> usize {
        self.log().lines().filter(|l| l.contains(needle)).count()
    }

    /// Every file entry of the archive with its SHA-256; empty when there is no archive.
    fn archived(&self) -> BTreeMap<String, Sha256Digest> {
        if !self.archive().exists() {
            return BTreeMap::new();
        }
        let mut open = engine::open(&self.archive(), &ArchiveKey::new(PASSWORD).expect("key")).expect("open");
        let names = open.entries().into_iter().map(|e| e.name).collect();
        open.hash_entries(&names).expect("hash").digests
    }

    /// Wait until each `(name, bytes)` is archived and its source is gone.
    fn wait_archived(&self, files: &[(&str, &[u8])]) {
        wait_until(&format!("{files:?} archived"), || {
            let archived = self.archived_if_readable();
            files
                .iter()
                .all(|(name, bytes)| !self.file(name).exists() && archived.get(*name) == Some(&Sha256Digest::of(bytes)))
        });
    }

    /// [`Watched::archived`], but empty while the archive is mid-rename or not yet written.
    fn archived_if_readable(&self) -> BTreeMap<String, Sha256Digest> {
        let Ok(mut open) = engine::open(&self.archive(), &ArchiveKey::new(PASSWORD).expect("key")) else {
            return BTreeMap::new();
        };
        let names = open.entries().into_iter().map(|e| e.name).collect();
        open.hash_entries(&names).map(|h| h.digests).unwrap_or_default()
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(POLL);
    }
}

fn names(map: &BTreeMap<String, Sha256Digest>) -> Vec<&str> {
    map.keys().map(String::as_str).collect()
}

#[test]
fn burst_is_one_rewrite() {
    let w = Watched::new(&["*.pdf"], DEBOUNCE);
    let daemon = w.start();
    w.unlock();
    let files: Vec<(String, Vec<u8>)> = (0..5)
        .map(|i| (format!("s{i}.pdf"), format!("statement {i}").into_bytes()))
        .collect();
    for (name, bytes) in &files {
        w.write(name, bytes);
    }
    let expected: Vec<(&str, &[u8])> = files.iter().map(|(n, b)| (n.as_str(), b.as_slice())).collect();
    w.wait_archived(&expected);
    let batches = w.batches();
    assert_eq!(batches.len(), 1, "{batches:#?}");
    assert!(batches[0].contains("batch of 5 into"), "{}", batches[0]);
    assert_eq!(
        names(&w.archived()),
        vec!["s0.pdf", "s1.pdf", "s2.pdf", "s3.pdf", "s4.pdf"]
    );
    drop(daemon);
}

#[test]
fn open_file_not_archived() {
    let w = Watched::new(&["*.pdf"], DEBOUNCE);
    let daemon = w.start();
    w.unlock();
    // Written and still open: no close, so no candidate, however long it sits still.
    let mut held = fs::File::create(w.file("held.pdf")).expect("create held.pdf");
    held.write_all(b"held open").expect("write");
    held.flush().expect("flush");
    // A file written and closed after it is the proof the watcher has looked since.
    w.write("done.pdf", b"closed");
    w.wait_archived(&[("done.pdf", b"closed")]);
    assert!(w.file("held.pdf").exists());
    assert_eq!(names(&w.archived()), vec!["done.pdf"]);
    // Closing it makes it a candidate.
    drop(held);
    w.wait_archived(&[("done.pdf", b"closed"), ("held.pdf", b"held open")]);
    assert_eq!(w.batches().len(), 2, "{:#?}", w.batches());
    drop(daemon);
}

#[test]
fn growing_file_waits_for_stable_size() {
    // A longer quiet period than the append interval by a wide margin, so a slow test machine
    // cannot pass for a stable file.
    let debounce = Duration::from_secs(1);
    let w = Watched::new(&["*.pdf"], debounce);
    let daemon = w.start();
    w.unlock();
    // Closed once (a candidate), then reopened and appended to without closing: only the size
    // and mtime say it is still being written.
    let mut expected = b"chunk 0;".to_vec();
    w.write("grow.pdf", &expected);
    let mut writer = fs::OpenOptions::new()
        .append(true)
        .open(w.file("grow.pdf"))
        .expect("reopen");
    let grow_until = Instant::now() + debounce * 3;
    let mut chunk = 1;
    while Instant::now() < grow_until {
        std::thread::sleep(debounce / 10);
        let bytes = format!("chunk {chunk};");
        writer.write_all(bytes.as_bytes()).expect("append");
        expected.extend_from_slice(bytes.as_bytes());
        chunk += 1;
        assert!(
            !w.archive().exists(),
            "grow.pdf was archived while growing (after {chunk} chunks)"
        );
        assert!(w.file("grow.pdf").exists());
    }
    drop(writer);
    w.wait_archived(&[("grow.pdf", &expected)]);
    assert_eq!(w.batches().len(), 1, "{:#?}", w.batches());
    drop(daemon);
}

#[test]
fn archive_write_does_not_retrigger() {
    // `*` matches the archive and every lokr helper name next to it.
    let w = Watched::new(&["*"], DEBOUNCE);
    let daemon = w.start();
    w.unlock();
    w.write("a.dat", b"alpha");
    w.wait_archived(&[("a.dat", b"alpha")]);
    // The first write's own events (temp, rename onto box.7z, lock, delete staging) would land in
    // this second batch, or in one of their own.
    w.write("b.dat", b"bravo");
    w.wait_archived(&[("a.dat", b"alpha"), ("b.dat", b"bravo")]);
    let done = format!("watch {}: batch into", w.inbox.display());
    wait_until("the second batch to finish", || w.count(&done) == 2);
    let batches = w.batches();
    assert_eq!(batches.len(), 2, "{batches:#?}");
    for (batch, name) in batches.iter().zip(["a.dat", "b.dat"]) {
        assert!(
            batch.contains(&format!("batch of 1 into {}: {name}", w.archive().display())),
            "{batch}"
        );
    }
    let log = w.log();
    assert!(!log.contains("failed"), "{log}");
    assert_eq!(names(&w.archived()), vec!["a.dat", "b.dat"]);
    drop(daemon);
}

#[test]
fn locked_archive_queues_until_unlock() {
    let w = Watched::new(&["*.pdf"], DEBOUNCE);
    let daemon = w.start();
    let no_key = format!("no key for {}", w.archive().display());
    w.write("a.pdf", b"alpha");
    w.write("b.pdf", b"bravo");
    wait_until("the first no-key warning", || w.count(&no_key) == 1);
    assert!(w.file("a.pdf").exists() && w.file("b.pdf").exists());
    assert!(!w.archive().exists());
    // A new file is a new batch, and one more warning; the held one is not warned about again.
    w.write("c.pdf", b"charlie");
    wait_until("the second no-key warning", || w.count(&no_key) == 2);
    assert!(w.log().contains("leaving 3 files in place"), "{}", w.log());
    assert!(!w.archive().exists());
    w.unlock();
    w.wait_archived(&[("a.pdf", b"alpha"), ("b.pdf", b"bravo"), ("c.pdf", b"charlie")]);
    assert_eq!(w.count(&no_key), 2);
    assert_eq!(w.batches().len(), 1, "{:#?}", w.batches());
    drop(daemon);
}

#[test]
fn rescan_picks_up_missed_files() {
    let w = Watched::new(&["*.pdf"], DEBOUNCE);
    let seam = w.env.root().join("seam");
    fs::create_dir_all(&seam).expect("mkdir seam");
    let daemon = w.env.start_daemon_with(&[(WATCH_SEAM_ENV, seam.as_os_str())]);
    w.unlock();
    // Every event from here on is lost, as in an overflowed inotify queue.
    fs::write(seam.join("mute"), b"").expect("mute");
    w.write("x.pdf", b"x-ray");
    w.write("y.pdf", b"yankee");
    // Only a rescan can find them now.
    fs::write(seam.join("rescan"), b"").expect("rescan");
    w.wait_archived(&[("x.pdf", b"x-ray"), ("y.pdf", b"yankee")]);
    assert!(!seam.join("rescan").exists(), "the trigger was consumed");
    assert!(w.log().contains("events were lost; rescanning"), "{}", w.log());
    drop(daemon);
}

#[test]
fn startup_scan_archives_files_already_there() {
    let w = Watched::new(&["*.pdf"], DEBOUNCE);
    w.write("before.pdf", b"was here first");
    w.write("skip.txt", b"not a pdf");
    // Written before the daemon starts: no event, only the startup scan finds it. With no key yet
    // it is held, and the unlock flushes it.
    let daemon = w.start();
    assert!(w.log().contains("startup scan found 1 files"), "{}", w.log());
    w.unlock();
    w.wait_archived(&[("before.pdf", b"was here first")]);
    assert!(w.file("skip.txt").exists());
    drop(daemon);
}

/// `lokr status --format json`, parsed: the `watchers` list.
fn watchers_status(w: &Watched) -> Vec<serde_json::Value> {
    let out = w.env.lokr(&["status", "--format", "json"], "");
    assert!(out.status.success(), "status: {}", text(&out.stderr));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("status json");
    report["watchers"].as_array().expect("watchers").clone()
}

#[test]
fn missing_watch_path_is_inactive_and_the_others_run() {
    let w = Watched::new(&["*.pdf"], DEBOUNCE);
    let missing = w.env.work().join("not-there");
    w.write_config(&[(&missing, &["*.pdf"], DEBOUNCE), (&w.inbox, &["*.pdf"], DEBOUNCE)]);
    let daemon = w.start();
    let watchers = watchers_status(&w);
    assert_eq!(watchers.len(), 2, "{watchers:?}");
    assert_eq!(
        watchers[0],
        serde_json::json!({
            "path": missing.display().to_string(),
            "archive": missing.join("box.7z").display().to_string(),
            "state": "inactive",
            "pending": 0,
            "reason": format!("watch path {} does not exist", w.env.shown(&missing)),
            "fix": "fix that watch entry in the lokr config, then systemctl --user restart lokr-daemon",
        })
    );
    assert_eq!(watchers[1]["path"], w.inbox.display().to_string());
    assert_eq!(watchers[1]["state"], "waiting for key");
    assert!(
        w.log()
            .contains(&format!("watch path {} does not exist", w.env.shown(&missing))),
        "{}",
        w.log()
    );
    w.unlock();
    w.write("still.pdf", b"watched");
    w.wait_archived(&[("still.pdf", b"watched")]);
    drop(daemon);
}

/// G4 acceptance: a watcher with no key and one file waiting reports `"state": "waiting for key"`
/// and `"pending": 1`, with the unlock command as its fix; after the unlock it is watching with
/// nothing pending.
#[test]
fn status_shows_waiting_for_key_with_pending_count() {
    let w = Watched::new(&["*.pdf"], DEBOUNCE);
    let daemon = w.start();
    w.write("z.pdf", b"zulu");
    let no_key = format!("no key for {}", w.archive().display());
    wait_until("the batch held for a key", || w.count(&no_key) == 1);
    let watchers = watchers_status(&w);
    assert_eq!(watchers.len(), 1, "{watchers:?}");
    assert_eq!(watchers[0]["state"], "waiting for key", "{watchers:?}");
    assert_eq!(watchers[0]["pending"], 1, "{watchers:?}");
    assert_eq!(
        watchers[0]["fix"],
        format!("lokr unlock {}", w.archive().display()),
        "{watchers:?}"
    );
    assert!(w.file("z.pdf").exists());

    w.unlock();
    w.wait_archived(&[("z.pdf", b"zulu")]);
    wait_until("the watcher to show watching with nothing pending", || {
        let watchers = watchers_status(&w);
        watchers[0]["state"] == "watching" && watchers[0]["pending"] == 0 && watchers[0].get("fix").is_none()
    });
    drop(daemon);
}
