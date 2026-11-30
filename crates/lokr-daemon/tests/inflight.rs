//! The `Operation` guard forgets the derived key when the last operation ends, after a key drop.
//! A drop-time forget would be undone by an operation that derives again afterwards; the guard's
//! forget runs after every store. Like `lokr-core`'s `forget.rs`, the test reads its own memory
//! and is the only test in this binary, so no other test derives a key in between.

#![allow(clippy::unwrap_used)]

use std::fs::{self, File};
use std::io::Cursor;
use std::os::unix::fs::FileExt;

use lokr_daemon::keystore::KeyStore;
use lokr_daemon::operation::{self, Operation};
use sevenz_rust2::encoder_options::AesEncoderOptions;
use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, Password};
use sha2::{Digest, Sha256};

const PASSWORD: &str = "forget-test-password-91c2";
const SALT: [u8; 16] = [0x5a; 16];
const POWER: u8 = 12;

/// 7-Zip's key derivation: SHA-256 over `2^power` rounds of salt, UTF-16LE password and an 8-byte
/// counter.
fn derived_key() -> [u8; 32] {
    let password: Vec<u8> = PASSWORD.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut sha = Sha256::new();
    for counter in 0..(1u64 << POWER) {
        sha.update(SALT);
        sha.update(&password);
        sha.update(counter.to_le_bytes());
    }
    sha.finalize().into()
}

fn encrypt_one_file() {
    let mut aes = AesEncoderOptions::new(Password::from(PASSWORD));
    aes.salt = SALT;
    aes.num_cycles_power = POWER;
    let mut writer = ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    writer.set_content_methods(vec![aes.into(), EncoderConfiguration::new(EncoderMethod::COPY)]);
    writer
        .push_archive_entry(ArchiveEntry::new_file("a.txt"), Some(&b"alpha"[..]))
        .unwrap();
    writer.finish().unwrap();
}

/// The writable mappings of this binary's own image: its `.data` and the anonymous `.bss` mapping
/// right after it, where a zero-initialized static lives.
fn image_data_regions() -> Vec<(u64, u64)> {
    let exe = fs::read_link("/proc/self/exe").unwrap();
    let exe = exe.to_str().unwrap();
    let maps = fs::read_to_string("/proc/self/maps").unwrap();
    let mut regions = Vec::new();
    let mut after_image = false;
    for line in maps.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (range, perms, path) = (fields[0], fields[1], fields.get(5).copied());
        let (start, end) = range.split_once('-').unwrap();
        let region = (
            u64::from_str_radix(start, 16).unwrap(),
            u64::from_str_radix(end, 16).unwrap(),
        );
        let ours = path == Some(exe);
        if perms.starts_with("rw") && (ours || (after_image && path.is_none())) {
            regions.push(region);
        }
        after_image = ours;
    }
    assert!(!regions.is_empty(), "no writable image mapping for {exe}");
    regions
}

fn image_holds(needle: &[u8]) -> bool {
    let memory = File::open("/proc/self/mem").unwrap();
    image_data_regions().into_iter().any(|(start, end)| {
        let mut bytes = vec![0u8; usize::try_from(end - start).unwrap()];
        memory.read_exact_at(&mut bytes, start).unwrap();
        bytes.windows(needle.len()).any(|window| window == needle)
    })
}

#[test]
fn a_guard_held_across_lock_all_forgets_what_the_operation_derived_after_it() {
    let key = derived_key();
    let mut store = KeyStore::default();
    store.insert("/archive.7z".into(), PASSWORD).unwrap();

    let guard = Operation::begin("inflight test");
    assert_eq!(store.lock_all().len(), 1);
    encrypt_one_file();
    assert!(
        image_holds(&key),
        "the derived key is not in the image's data: the scan proves nothing"
    );
    drop(guard);
    assert_eq!(operation::in_flight(), 0);
    assert!(
        !image_holds(&key),
        "the derived key is still cached after the last operation ended"
    );
}
