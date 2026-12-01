//! The stress suite (`otto stress`, on demand, outside `ci`): every command on phone-sized files,
//! a video of `L` MiB (`LOKR_STRESS_MIB`, default 3584, 30 minutes of 1080p30; at least 64), a
//! 10 MiB document, 2-5 MiB photos and 1-4 KiB notes, and add, checkout, merge and rm on 5,000
//! files, against a real `lokr-daemon` built in release. Every daemon runs under the systemd user
//! open-file limits (soft 1024, hard 524288). Each measured step runs in a fresh daemon whose
//! peak-RSS growth is printed with `L`, the codec baseline `B` and the wall time; a streaming step
//! must grow by less than `B + L/2`. After every step the archive or the checkout tree is compared
//! to the model, streamed, never against lokr's own output.
//!
//! `passwd` re-encrypts the whole phone batch, staged on tmpfs.
//!
//! Every stress test is `#[ignore]`d. The harness's own checks at the bottom run in `otto test`.

mod common;

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::corpus;
use common::stress::{self, Bound, Stress, lokr_ok};
use common::{Env, counts_line, text};
use lokr_core::collision::{SuffixForm, conflict_name};
use lokr_core::digest::Sha256Digest;
use lokr_core::testdata::{self, Generated, Model, ModelEntry};

const PW: &str = "Granite-Orchid-4471-stress";
const SECOND_PW: &str = "Copper-Willow-9032-second";
const BIG: &str = testdata::STRESS_VIDEO;
const MIB: u64 = stress::MIB;
/// The lone file of the rm test's second batch: a 3-minute 1080p30 clip.
const CLIP_LEN: u64 = 360 * MIB;
const WATCH_DEBOUNCE_MS: u64 = 10_000;
const WATCH_CHUNKS: u64 = 16;
const WATCH_PAUSE: Duration = Duration::from_millis(250);
/// The longest allowed time between two closes: well under the debounce, so the debounce, not a
/// slow chunk, is what holds the batch back.
const WATCH_MAX_GAP: Duration = Duration::from_secs(5);
const WATCH_WAIT: Duration = Duration::from_secs(4 * 3600);

fn line(password: &str) -> String {
    format!("{password}\n")
}

/// A new archive's password, then its confirmation line.
fn new_archive(password: &str) -> String {
    format!("{password}\n{password}\n")
}

/// The stress corpus without its 5,000-file count axis: the video, the document, the photos and
/// the notes, every parent a dir entry. What one `lokr add box.7z stress` puts in a single solid
/// block.
fn phone_batch(large: u64) -> Model {
    let mut model = testdata::stress_corpus(large);
    model.retain(|name, _| !name.starts_with("stress/many"));
    model
}

/// The tmpfs a test needs at its peak: three copies of the video (e.g. the archive, a checkout
/// or a staged copy, and the temp archive a write builds beside it) plus 1 GiB for the photos,
/// the clip and the rest.
fn tmpfs_need(large: u64) -> u64 {
    3 * large + 1024 * MIB
}

fn generated(model: &Model, name: &str) -> Generated {
    match model.get(name) {
        Some(ModelEntry::Generated(generated)) => generated.clone(),
        other => panic!("{name} is not a generated file of the model: {other:?}"),
    }
}

/// `lokr checkout`; returns the checkout dir.
fn checkout(env: &Env, archive: &Path) -> PathBuf {
    let dir = PathBuf::from(lokr_ok(env, &["checkout", &archive.display().to_string()], "").trim());
    assert!(dir.is_dir(), "{} is not a dir", dir.display());
    dir
}

/// `lokr checkin` of the checkout at `dir`; the dir is gone afterwards. Returns stdout.
fn checkin(env: &Env, dir: &Path, stdin: &str) -> String {
    let id = dir.file_name().expect("id").to_string_lossy().into_owned();
    let out = lokr_ok(env, &["checkin", &id], stdin);
    assert!(!dir.exists(), "checkin leaves {} behind", dir.display());
    out
}

/// Add `model`, written under the work dir, to `archive` with one `lokr add <archive> stress` in
/// the setup daemon. Every source is deleted.
fn add_in_setup(s: &mut Stress, model: &Model, archive: &str, top: &str, password: &str) {
    s.step(format!("setup: add {top} to {archive}"));
    corpus::write_to(&s.env.work(), model);
    s.lokr_ok(&["add", archive, top], &new_archive(password));
    assert!(!s.env.work().join(top).exists(), "add deletes every source");
}

/// The last watch chunk: what the first `WATCH_CHUNKS - 1` chunks of `chunk_len` leave of `total`.
fn last_chunk_len(chunk_len: u64, total: u64) -> u64 {
    total - chunk_len * (WATCH_CHUNKS - 1)
}

fn file_digest(path: &Path) -> Sha256Digest {
    let mut file = fs::File::open(path).unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
    Sha256Digest::of_reader(&mut file).unwrap_or_else(|e| panic!("hash {}: {e}", path.display()))
}

fn daemon_log(env: &Env) -> String {
    text(&fs::read(env.root().join("data/lokr/logs/lokr-daemon.log")).unwrap_or_default())
}

/// Entries of `model` that `name` selects as an rm operand: itself and its slash-bounded subtree.
fn subtree(model: &Model, name: &str) -> Vec<String> {
    let prefix = format!("{name}/");
    model
        .entries()
        .keys()
        .filter(|entry| *entry == name || entry.starts_with(&prefix))
        .cloned()
        .collect()
}

#[test]
#[ignore = "stress: run by `otto stress`"]
fn stress_add_and_checkout_large_files() {
    let mut s = Stress::new("stress_add_and_checkout_large_files", tmpfs_need);
    let model = phone_batch(s.large);
    let archive = s.env.work().join("box.7z");
    let keys = [(archive.as_path(), PW)];

    s.step("1 add: write the sources");
    corpus::write_to(&s.env.work(), &model);
    let out = s.measure(
        "1 add the video, document, photos and notes",
        Bound::Streaming,
        &keys,
        |env| lokr_ok(env, &["add", "box.7z", "stress"], ""),
    );
    assert_eq!(
        counts_line(&out),
        format!(
            "{}: added {}, replaced 0, unchanged 0",
            s.env.shown(&archive),
            model.len()
        )
    );
    assert!(!s.env.work().join("stress").exists(), "add deletes every source");
    s.step("1 add: compare");
    corpus::assert_archive_eq(&archive, PW, &model);

    let dir = s.measure("2 checkout", Bound::Streaming, &keys, |env| checkout(env, &archive));
    s.step("2 checkout: compare");
    corpus::assert_tree_eq(&dir, &model);

    let before = file_digest(&archive);
    let out = s.measure("3 checkin unchanged", Bound::Streaming, &keys, |env| {
        checkin(env, &dir, "")
    });
    assert!(out.contains(": 0 files written back"), "{out}");
    s.step("3 checkin: compare");
    assert_eq!(file_digest(&archive), before, "an unchanged checkin writes nothing");
    corpus::assert_archive_eq(&archive, PW, &model);
    s.finish();
}

#[test]
#[ignore = "stress: run by `otto stress`"]
fn stress_checkin_writes_back_large_edits() {
    let mut s = Stress::new("stress_checkin_writes_back_large_edits", tmpfs_need);
    let mut model = phone_batch(s.large);
    let archive = s.env.work().join("box.7z");
    s.start_setup();
    add_in_setup(&mut s, &model, "box.7z", "stress", PW);
    s.step("setup: checkout");
    let dir = checkout(&s.env, &archive);
    s.stop();

    // Edits land after the setup daemon stopped, so its shutdown save has nothing to write.
    s.step("edit the checkout");
    let half = s.large / 2;
    let mut big = generated(&model, BIG);
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join(BIG))
        .expect("open the large file");
    let mut byte = [0u8];
    file.seek(SeekFrom::Start(half)).expect("seek");
    file.read_exact(&mut byte).expect("read");
    let flipped = byte[0] ^ 0xFF;
    file.seek(SeekFrom::Start(half)).expect("seek");
    file.write_all(&[flipped]).expect("flip");
    file.seek(SeekFrom::End(0)).expect("seek end");
    file.write_all(&[0x5A]).expect("append");
    drop(file);
    big.set_byte(half, flipped);
    big.push(0x5A);
    model.generated(BIG, big);
    let sibling = model
        .entries()
        .keys()
        .find(|name| name.starts_with("stress/notes/"))
        .cloned()
        .expect("a note beside the video");
    let edited = testdata::compressible("an edited sibling", 1500);
    fs::write(dir.join(&sibling), &edited).expect("edit the sibling");
    model.file(sibling, edited);

    let out = s.measure(
        "checkin: video flipped at L/2 and appended 1, a note edited",
        Bound::Recorded,
        &[(&archive, PW)],
        |env| checkin(env, &dir, ""),
    );
    assert!(out.contains(": 2 files written back"), "{out}");
    s.step("checkin: compare");
    corpus::assert_archive_eq(&archive, PW, &model);
    s.finish();
}

#[test]
#[ignore = "stress: run by `otto stress`"]
fn stress_replace_large_file() {
    let mut s = Stress::new("stress_replace_large_file", tmpfs_need);
    let mut model = phone_batch(s.large);
    let archive = s.env.work().join("box.7z");
    s.start_setup();
    add_in_setup(&mut s, &model, "box.7z", "stress", PW);
    s.stop();

    s.step("replace: write the new bytes");
    let replacement = Generated::incompressible("a replacement for the video", s.large);
    let mut source = Model::new();
    source.generated(BIG, replacement.clone());
    corpus::write_to(&s.env.work(), &source);
    // A file is named by its file name: the nested name is reached by re-adding the root.
    let out = s.measure("replace the video", Bound::Recorded, &[(&archive, PW)], |env| {
        lokr_ok(env, &["add", "--replace", "box.7z", "stress"], "")
    });
    assert_eq!(
        out,
        format!("{}: added 0, replaced 1, unchanged 2\n", s.env.shown(&archive))
    );
    assert!(!s.env.work().join(BIG).exists(), "add deletes the source");
    model.generated(BIG, replacement);
    s.step("replace: compare");
    corpus::assert_archive_eq(&archive, PW, &model);
    s.finish();
}

#[test]
#[ignore = "stress: run by `otto stress`"]
fn stress_merge_large_files() {
    let mut s = Stress::new("stress_merge_large_files", tmpfs_need);
    let large = s.large;
    // Photos on both sides; the video arrives only in SRC and goes through staging.
    let same = Generated::incompressible("merge: same in both", 4 * MIB + 17);
    let held = Generated::incompressible("merge: DST's conflict.bin", 3 * MIB + 5);
    let incoming = Generated::incompressible("merge: SRC's conflict.bin", 5 * MIB - 3);
    let new = Generated::incompressible("merge: new in SRC", large);
    let mut dst = Model::new();
    dst.generated("big/same.bin", same.clone())
        .generated("big/conflict.bin", held);
    dst.add_parent_dirs();
    let mut src = Model::new();
    src.generated("big/same.bin", same)
        .generated("big/conflict.bin", incoming.clone())
        .generated("big/new.bin", new.clone());
    src.add_parent_dirs();
    let dst_archive = s.env.work().join("dst.7z");
    let src_archive = s.env.work().join("src.7z");
    s.start_setup();
    add_in_setup(&mut s, &dst, "dst.7z", "big", PW);
    add_in_setup(&mut s, &src, "src.7z", "big", SECOND_PW);
    s.stop();

    let renamed = conflict_name(
        "big/conflict.bin",
        &Sha256Digest::of_reader(&mut incoming.reader()).expect("hash"),
        SuffixForm::Short,
    );
    let hex = renamed
        .strip_prefix("big/conflict.lokr-")
        .and_then(|rest| rest.strip_suffix(".bin"))
        .expect("the keep-both name form");
    assert!(
        hex.len() == 8 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        "{renamed}"
    );
    let out = s.measure(
        "merge SRC (video + 2 photos) into DST (2 photos)",
        Bound::Streaming,
        &[(&src_archive, SECOND_PW), (&dst_archive, PW)],
        |env| lokr_ok(env, &["merge", "src.7z", "dst.7z"], ""),
    );
    assert_eq!(
        out,
        format!(
            "merged {} into {}: added 1, renamed 1, deduped 2\n  big/conflict.bin holds other content in {}; the incoming entry is saved as {renamed}\n",
            s.env.shown(&src_archive),
            s.env.shown(&dst_archive),
            s.env.shown(&dst_archive)
        )
    );
    dst.generated(renamed, incoming).generated("big/new.bin", new);

    s.step("merge: compare");
    let staging = s.env.root().join("run/lokr/merge");
    let left: Vec<_> = fs::read_dir(&staging)
        .expect("staging root")
        .map(|e| e.expect("entry").path())
        .collect();
    assert!(left.is_empty(), "staging left behind: {left:?}");
    assert!(!src_archive.exists(), "merge deletes SRC");
    corpus::assert_archive_eq(&dst_archive, PW, &dst);
    s.finish();
}

#[test]
#[ignore = "stress: run by `otto stress`"]
fn stress_watch_archives_a_large_file_written_slowly() {
    let mut s = Stress::new("stress_watch_archives_a_large_file_written_slowly", tmpfs_need);
    let inbox = s.env.work().join("inbox");
    fs::create_dir_all(&inbox).expect("mkdir inbox");
    let config = s.env.root().join("config/lokr");
    fs::create_dir_all(&config).expect("mkdir config");
    fs::write(
        config.join("lokr.yml"),
        format!(
            "watch:\n  - path: {}\n    patterns: [\"*.bin\"]\n    archive: box.7z\n    debounce: {WATCH_DEBOUNCE_MS}ms\n",
            inbox.display()
        ),
    )
    .expect("write config");
    let archive = inbox.join("box.7z");
    let source = inbox.join("big.bin");
    let batch_marker = format!("watch {}: batch of ", inbox.display());
    let done_marker = format!("watch {}: batch into {} done", inbox.display(), archive.display());
    let count = |env: &Env, marker: &str| daemon_log(env).lines().filter(|l| l.contains(marker)).count();

    // Each chunk is generated as it is written, never held: a 30-minute video is 3.5 GiB.
    let file = Generated::incompressible("stress/watch/big.bin", s.large);
    let chunk_len = s.large / WATCH_CHUNKS;
    let (out, max_gap) = s.measure(
        "watch: 16 chunks of L/16, each generated as written, 10 s debounce",
        Bound::Streaming,
        &[(&archive, PW)],
        |env| {
            let mut bytes = file.reader();
            let mut last_close: Option<Instant> = None;
            let mut max_gap = Duration::ZERO;
            for i in 0..WATCH_CHUNKS {
                if i > 0 {
                    std::thread::sleep(WATCH_PAUSE);
                }
                assert_eq!(
                    count(env, &batch_marker),
                    0,
                    "the batch started before close {} of {WATCH_CHUNKS}",
                    i + 1
                );
                let len = if i + 1 == WATCH_CHUNKS {
                    last_chunk_len(chunk_len, file.len())
                } else {
                    chunk_len
                };
                let mut writer = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&source)
                    .expect("open the source");
                let written = io::copy(&mut (&mut bytes).take(len), &mut writer).expect("append a chunk");
                assert_eq!(written, len);
                drop(writer);
                let closed = Instant::now();
                if let Some(previous) = last_close {
                    max_gap = max_gap.max(closed - previous);
                }
                last_close = Some(closed);
            }
            assert_eq!(count(env, &batch_marker), 0, "the batch started before the last close");
            let deadline = Instant::now() + WATCH_WAIT;
            while count(env, &done_marker) == 0 {
                assert!(Instant::now() < deadline, "no finished batch within {WATCH_WAIT:?}");
                std::thread::sleep(Duration::from_millis(100));
            }
            (daemon_log(env), max_gap)
        },
    );
    eprintln!(
        "stress: stress_watch_archives_a_large_file_written_slowly: longest gap between closes {:.2} s (limit {:.0} s, debounce {} s)",
        max_gap.as_secs_f64(),
        WATCH_MAX_GAP.as_secs_f64(),
        WATCH_DEBOUNCE_MS / 1000
    );
    assert!(
        max_gap < WATCH_MAX_GAP,
        "a chunk took {max_gap:?} between closes; over {WATCH_MAX_GAP:?} the debounce is no longer what is tested"
    );
    let batches: Vec<&str> = out.lines().filter(|l| l.contains(&batch_marker)).collect();
    assert_eq!(batches.len(), 1, "{batches:#?}");
    assert!(batches[0].contains("batch of 1 into"), "{}", batches[0]);
    assert!(!source.exists(), "the watch deletes the source");
    s.step("watch: compare");
    let mut model = Model::new();
    model.generated("big.bin", file);
    corpus::assert_archive_eq(&archive, PW, &model);
    s.finish();
}

#[test]
#[ignore = "stress: run by `otto stress`"]
fn stress_rm_large_and_shared_blocks() {
    let mut s = Stress::new("stress_rm_large_and_shared_blocks", tmpfs_need);
    let mut model = phone_batch(s.large);
    let archive = s.env.work().join("box.7z");
    let keys = [(archive.as_path(), PW)];
    let lone = Generated::incompressible("stress/clip.bin", CLIP_LEN);
    s.start_setup();
    add_in_setup(&mut s, &model, "box.7z", "stress", PW);
    s.step("setup: add a 3-minute clip alone in a second batch");
    let mut second = Model::new();
    second.generated("stress/clip.bin", lone.clone());
    corpus::write_to(&s.env.work(), &second);
    // Through its directory, so the entry is `stress/clip.bin`, not `clip.bin`.
    let out = s.lokr_ok(&["add", "box.7z", "stress"], "");
    assert!(out.contains("added 1, replaced 0, unchanged 1"), "{out}");
    assert!(
        !s.env.work().join("stress").exists(),
        "the emptied source dir is removed"
    );
    model.generated("stress/clip.bin", lone);
    s.stop();

    let mut removed = subtree(&model, "stress/photos");
    removed.extend(subtree(&model, "stress/notes"));
    let out = s.measure(
        "1 rm the photos and notes; the video and document are re-encoded",
        Bound::Recorded,
        &keys,
        |env| lokr_ok(env, &["rm", "box.7z", "stress/photos", "stress/notes"], ""),
    );
    assert!(
        out.starts_with(&format!("{}: removed {}\n", s.env.shown(&archive), removed.len())),
        "{out}"
    );
    let log = daemon_log(&s.env);
    assert!(
        log.contains(&format!(
            "remove: {}: removed {} (1 decoded,",
            archive.display(),
            removed.len()
        )),
        "the shared block is decoded: {log}"
    );
    for name in &removed {
        model.remove(name);
    }
    s.step("1 rm: compare");
    corpus::assert_archive_eq(&archive, PW, &model);

    let out = s.measure("2 rm the clip; its block is dropped", Bound::Streaming, &keys, |env| {
        lokr_ok(env, &["rm", "box.7z", "stress/clip.bin"], "")
    });
    assert_eq!(
        out,
        format!("{}: removed 1\n  stress/clip.bin\n", s.env.shown(&archive))
    );
    let dropped = format!("remove: {}: removed 1 (0 decoded, ", archive.display());
    let log = daemon_log(&s.env);
    let line = log
        .lines()
        .find(|l| l.contains(&dropped))
        .unwrap_or_else(|| panic!("no {dropped:?} line: {log}"));
    assert!(line.ends_with(", 1 dropped blocks)"), "{line}");
    model.remove("stress/clip.bin");
    s.step("2 rm: compare");
    corpus::assert_archive_eq(&archive, PW, &model);
    s.finish();
}

#[test]
#[ignore = "stress: run by `otto stress`"]
fn stress_many_files() {
    let mut s = Stress::new("stress_many_files", tmpfs_need);
    let mut model = testdata::stress_corpus(s.large);
    model.retain(|name, _| name.starts_with("stress/many/"));
    model.add_parent_dirs();
    let files = model
        .entries()
        .keys()
        .filter(|name| model.bytes(name).is_some())
        .count();
    assert_eq!(files, 5000);
    eprintln!(
        "stress: stress_many_files: {files} entries in {} dirs",
        model.len() - files
    );
    let archive = s.env.work().join("box.7z");
    let second_archive = s.env.work().join("second.7z");
    let mut second = Model::new();
    second.file("other/note.txt", testdata::compressible("second's own note", 900));
    second.add_parent_dirs();
    s.start_setup();
    add_in_setup(&mut s, &second, "second.7z", "other", SECOND_PW);
    s.stop();

    s.step("1 add: write the sources");
    corpus::write_to(&s.env.work(), &model);
    let out = s.measure(
        "1 add 5,000 files under a 1024 fd soft limit",
        Bound::Recorded,
        &[(&archive, PW)],
        |env| lokr_ok(env, &["add", "box.7z", "stress"], ""),
    );
    assert_eq!(
        counts_line(&out),
        format!(
            "{}: added {}, replaced 0, unchanged 0",
            s.env.shown(&archive),
            model.len()
        )
    );
    assert!(!s.env.work().join("stress").exists(), "add deletes every source");
    s.step("1 add: compare");
    corpus::assert_archive_eq(&archive, PW, &model);

    let dir = s.measure("2 checkout 5,000 files", Bound::Recorded, &[(&archive, PW)], |env| {
        checkout(env, &archive)
    });
    s.step("2 checkout: compare");
    corpus::assert_tree_eq(&dir, &model);
    s.step("2 checkout: check in (unmeasured)");
    s.start_setup();
    let out = checkin(&s.env, &dir, &line(PW));
    assert!(out.contains(": 0 files written back"), "{out}");
    s.stop();

    // The merge consumes its SRC: merge a byte copy, so box.7z stays for the rm below.
    let copy = s.env.work().join("box-copy.7z");
    s.start_setup();
    fs::copy(&archive, &copy).expect("copy box.7z");
    s.stop();
    let out = s.measure(
        "3 merge 5,000 files into a second archive",
        Bound::Recorded,
        &[(&copy, PW), (&second_archive, SECOND_PW)],
        |env| lokr_ok(env, &["merge", "box-copy.7z", "second.7z"], ""),
    );
    assert_eq!(
        out,
        format!(
            "merged {} into {}: added {}, renamed 0, deduped 0\n",
            s.env.shown(&copy),
            s.env.shown(&second_archive),
            model.len()
        )
    );
    assert!(!copy.exists(), "merge deletes SRC");
    for (name, entry) in model.entries() {
        match entry {
            ModelEntry::Dir => second.dir(name.clone()),
            ModelEntry::File(bytes) => second.file(name.clone(), bytes.clone()),
            ModelEntry::Generated(generated) => second.generated(name.clone(), generated.clone()),
        };
    }
    s.step("3 merge: compare");
    corpus::assert_archive_eq(&second_archive, SECOND_PW, &second);

    // Half the directories: d00, d02, ..., d48, each with its subtree.
    let pattern = "stress/many/d?[02468]";
    let removed: Vec<String> = model
        .entries()
        .keys()
        .filter(|name| {
            name.split('/')
                .nth(2)
                .is_some_and(|dir| dir.len() == 3 && dir.ends_with(['0', '2', '4', '6', '8']))
        })
        .cloned()
        .collect();
    assert_eq!(removed.len(), 25 * 101);
    // Each name as JSON: two quotes, plus a separator. Over the 64 KiB reply preview.
    let encoded: usize = removed.iter().map(|name| name.len() + 3).sum();
    assert!(encoded > 64 * 1024, "{encoded}");
    let out = s.measure("4 rm --glob half the dirs", Bound::Recorded, &[(&archive, PW)], |env| {
        lokr_ok(env, &["rm", "--glob", "box.7z", pattern], "")
    });
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines.first().copied(),
        Some(format!("{}: removed {}", s.env.shown(&archive), removed.len()).as_str())
    );
    let more: usize = lines
        .last()
        .and_then(|last| last.strip_prefix("  ... and "))
        .and_then(|rest| rest.strip_suffix(" more"))
        .and_then(|count| count.parse().ok())
        .unwrap_or_else(|| panic!("no `... and M more` line: {:?}", lines.last()));
    assert!(more > 0);
    let listed: Vec<&str> = lines[1..lines.len() - 1]
        .iter()
        .map(|l| l.strip_prefix("  ").expect("an indented name"))
        .collect();
    assert_eq!(listed.len() + more, removed.len());
    assert_eq!(
        listed,
        removed[..listed.len()].iter().map(String::as_str).collect::<Vec<_>>()
    );
    for name in &removed {
        model.remove(name);
    }
    s.step("4 rm: compare");
    corpus::assert_archive_eq(&archive, PW, &model);
    corpus::assert_archive_eq(&second_archive, SECOND_PW, &second);
    s.finish();
}

/// `passwd` decodes every block to tmpfs and re-encodes it, streaming: the daemon's growth stays
/// under `B + L/2` with the video in the archive. The key is cached, so stdin is the new password
/// twice.
#[test]
#[ignore = "stress: run by `otto stress`"]
fn stress_passwd_large_file() {
    let mut s = Stress::new("stress_passwd_large_file", tmpfs_need);
    let model = phone_batch(s.large);
    let archive = s.env.work().join("box.7z");
    s.start_setup();
    add_in_setup(&mut s, &model, "box.7z", "stress", PW);
    s.stop();

    let out = s.measure(
        "passwd: re-encrypt the video, document, photos and notes",
        Bound::Streaming,
        &[(&archive, PW)],
        |env| lokr_ok(env, &["passwd", "box.7z"], &new_archive(SECOND_PW)),
    );
    assert_eq!(out, format!("changed the password of {}\n", s.env.shown(&archive)));
    s.step("passwd: compare");
    let staging = s.env.root().join("run/lokr/merge");
    let left: Vec<_> = fs::read_dir(&staging)
        .expect("staging root")
        .map(|e| e.expect("entry").path())
        .collect();
    assert!(left.is_empty(), "staging left behind: {left:?}");
    corpus::assert_archive_eq(&archive, SECOND_PW, &model);
    s.finish();
}

// The harness's own checks: cheap, not ignored, so `otto test` runs them.

#[test]
fn stress_mib_defaults_to_3584_and_refuses_below_64() {
    assert_eq!(stress::mib_from(None), 3584);
    assert_eq!(stress::mib_from(Some("64")), 64);
    assert_eq!(stress::mib_from(Some(" 1024 ")), 1024);
    assert!(std::panic::catch_unwind(|| stress::mib_from(Some("63"))).is_err());
    assert!(std::panic::catch_unwind(|| stress::mib_from(Some("lots"))).is_err());
}

#[test]
fn proc_status_lines_parse_in_kib() {
    let status = "Name:\tlokr-daemon\nVmHWM:\t  204800 kB\nVmRSS:\t   10240 kB\n";
    assert_eq!(stress::parse_status_kib(status, "VmHWM"), Some(204_800));
    assert_eq!(stress::parse_status_kib(status, "VmRSS"), Some(10_240));
    assert_eq!(stress::parse_status_kib(status, "VmSwap"), None);
    assert_eq!(stress::parse_status_kib("VmRSS:\t12 pages\n", "VmRSS"), None);
    let own = stress::proc_status_bytes(i32::try_from(std::process::id()).expect("pid"), "VmHWM");
    assert!(own > 0);
}

#[test]
fn mount_of_a_path_is_a_prefix_of_it() {
    let dir = std::env::temp_dir();
    assert!(dir.starts_with(stress::mount_of(&dir)));
    assert_eq!(stress::mount_of(Path::new("/")), PathBuf::from("/"));
    // The longest mount point wins: `/proc` over `/`.
    assert_eq!(stress::mount_of(Path::new("/proc/self/status")), PathBuf::from("/proc"));
    assert!(stress::free_bytes(&dir) > 0);
}
