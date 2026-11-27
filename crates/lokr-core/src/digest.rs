//! SHA-256 content digests: the content half of the dedupe key `(entry name, SHA-256)`.
//! 7z stores only CRC32, so lokr computes these by streaming bytes through a hasher; they are
//! never stored in the archive.

use std::fmt;
use std::io::{self, Read};
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};

/// A SHA-256 digest of an entry's contents.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sha256Digest([u8; 32]);

impl Sha256Digest {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Digest of an in-memory buffer.
    pub fn of(data: &[u8]) -> Self {
        Self(Sha256::digest(data).into())
    }

    /// Digest of everything `reader` yields, streamed.
    pub fn of_reader(reader: &mut dyn Read) -> io::Result<Self> {
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Ok(Self(hasher.finalize().into()))
    }

    /// The digest of zero bytes: what an empty file hashes to.
    pub fn empty() -> Self {
        Self::of(&[])
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// All 64 lowercase hex digits.
    pub fn to_hex(&self) -> String {
        let mut out = String::with_capacity(64);
        for byte in self.0 {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }

    /// Parse 64 hex digits (either case), the form [`Sha256Digest::to_hex`] writes. Anything else
    /// is `None`.
    pub fn from_hex(text: &str) -> Option<Self> {
        if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut bytes = [0u8; 32];
        for (byte, pair) in bytes.iter_mut().zip(text.as_bytes().chunks(2)) {
            let pair = std::str::from_utf8(pair).ok()?;
            *byte = u8::from_str_radix(pair, 16).ok()?;
        }
        Some(Self(bytes))
    }

    /// The first 8 hex digits, used by the short `conflict_name` suffix.
    pub fn short_hex(&self) -> String {
        self.to_hex().chars().take(8).collect()
    }
}

impl fmt::Debug for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sha256Digest({})", self.to_hex())
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// What a [`HashingReader`] saw: the digest and the byte count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hashed {
    pub sha256: Sha256Digest,
    pub size: u64,
}

/// Where a [`HashingReader`] leaves its result once the inner reader hits EOF. Shared because the
/// reader itself is handed to the 7z encoder and consumed there.
#[derive(Clone, Default)]
pub struct DigestSlot(Arc<Mutex<Option<Hashed>>>);

impl DigestSlot {
    /// The result, or `None` when the reader never reached EOF.
    pub fn get(&self) -> Option<Hashed> {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set(&self, hashed: Hashed) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(hashed);
    }
}

/// A reader that hashes what passes through it, so a source is hashed while it feeds the
/// encoder instead of in a second pass.
pub struct HashingReader<R> {
    inner: R,
    hasher: Option<Sha256>,
    size: u64,
    slot: DigestSlot,
}

impl<R: Read> HashingReader<R> {
    pub fn new(inner: R) -> (Self, DigestSlot) {
        let slot = DigestSlot::default();
        let reader = Self {
            inner,
            hasher: Some(Sha256::new()),
            size: 0,
            slot: slot.clone(),
        };
        (reader, slot)
    }
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n == 0 {
            if let Some(hasher) = self.hasher.take() {
                self.slot.set(Hashed {
                    sha256: Sha256Digest(hasher.finalize().into()),
                    size: self.size,
                });
            }
        } else if let Some(hasher) = self.hasher.as_mut() {
            hasher.update(&buf[..n]);
            self.size += n as u64;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn known_digest_of_abc() {
        assert_eq!(
            Sha256Digest::of(b"abc").to_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(Sha256Digest::of(b"abc").short_hex(), "ba7816bf");
    }

    #[test]
    fn hashing_reader_matches_one_shot_and_sets_slot_only_at_eof() {
        let data = vec![7u8; 200_000];
        let (mut reader, slot) = HashingReader::new(data.as_slice());
        let mut first = [0u8; 10];
        reader.read_exact(&mut first).unwrap();
        assert_eq!(slot.get(), None, "no digest before EOF");
        io::copy(&mut reader, &mut io::sink()).unwrap();
        assert_eq!(
            slot.get(),
            Some(Hashed {
                sha256: Sha256Digest::of(&data),
                size: data.len() as u64
            })
        );
    }

    #[test]
    fn from_hex_round_trips_and_rejects_garbage() {
        let digest = Sha256Digest::of(b"abc");
        assert_eq!(Sha256Digest::from_hex(&digest.to_hex()), Some(digest));
        assert_eq!(Sha256Digest::from_hex(&digest.to_hex().to_uppercase()), Some(digest));
        assert_eq!(Sha256Digest::from_hex("abc"), None);
        assert_eq!(Sha256Digest::from_hex(&"g".repeat(64)), None);
        assert_eq!(Sha256Digest::from_hex(&"+1".repeat(32)), None);
        assert_eq!(Sha256Digest::from_hex(&"é".repeat(32)), None);
    }

    #[test]
    fn of_reader_of_nothing_is_empty_digest() {
        let mut empty: &[u8] = &[];
        assert_eq!(Sha256Digest::of_reader(&mut empty).unwrap(), Sha256Digest::empty());
    }
}
