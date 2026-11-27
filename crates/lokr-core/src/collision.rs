//! Keep-both collision naming (merge, and checkout write-back when the archive entry also
//! changed): the incoming entry is renamed `<stem>.lokr-<first 8 hex of sha256><.ext>`. The rename
//! is deterministic, so a re-merge dedupes. When that name is also taken by different content the
//! full 64-hex digest is used, and when that is taken too it is an error before anything is
//! written.

use thiserror::Error;

use crate::digest::Sha256Digest;

/// Which digest suffix [`conflict_name`] uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuffixForm {
    /// The first 8 hex digits.
    Short,
    /// All 64 hex digits.
    Full,
}

/// What currently sits at an entry name in the destination archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Free,
    /// A file (empty or not) with this content digest.
    File(Sha256Digest),
    /// A directory entry: never the same content as an incoming file.
    Dir,
}

/// Where an incoming entry goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    /// The same content already sits at `name`: no new entry.
    Dedupe { name: String },
    /// Write the incoming entry as `name`.
    Insert { name: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CollisionError {
    #[error("cannot place {name:?}: {full_name:?} is already taken by different content")]
    FullHashNameTaken { name: String, full_name: String },
}

/// `<stem>.lokr-<hex><.ext>` for `name`, where `<hex>` is the short or full digest. Only the last
/// path segment is renamed; a leading dot (`.bashrc`) is part of the stem, not an extension.
pub fn conflict_name(name: &str, sha256: &Sha256Digest, form: SuffixForm) -> String {
    let hex = match form {
        SuffixForm::Short => sha256.short_hex(),
        SuffixForm::Full => sha256.to_hex(),
    };
    let (dir, file) = match name.rfind('/') {
        Some(slash) => name.split_at(slash + 1),
        None => ("", name),
    };
    let (stem, ext) = match file.rfind('.') {
        Some(dot) if dot > 0 => file.split_at(dot),
        _ => (file, ""),
    };
    format!("{dir}{stem}.lokr-{hex}{ext}")
}

/// Place an incoming entry under the keep-both rule. `slot` reports what occupies a name in the
/// destination.
pub fn place_keep_both(
    name: &str,
    sha256: &Sha256Digest,
    slot: impl Fn(&str) -> Slot,
) -> Result<Placement, CollisionError> {
    let short = conflict_name(name, sha256, SuffixForm::Short);
    let full = conflict_name(name, sha256, SuffixForm::Full);
    for candidate in [name, short.as_str(), full.as_str()] {
        match slot(candidate) {
            Slot::Free => {
                return Ok(Placement::Insert {
                    name: candidate.to_string(),
                });
            }
            Slot::File(occupant) if occupant == *sha256 => {
                return Ok(Placement::Dedupe {
                    name: candidate.to_string(),
                });
            }
            Slot::File(_) | Slot::Dir => {}
        }
    }
    Err(CollisionError::FullHashNameTaken {
        name: name.to_string(),
        full_name: full,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::collections::BTreeMap;

    use super::*;

    fn slots(map: &BTreeMap<String, Slot>) -> impl Fn(&str) -> Slot + '_ {
        move |name| map.get(name).copied().unwrap_or(Slot::Free)
    }

    #[test]
    fn conflict_name_forms() {
        let sha = Sha256Digest::of(b"abc");
        assert_eq!(
            conflict_name("dir/file.pdf", &sha, SuffixForm::Short),
            "dir/file.lokr-ba7816bf.pdf"
        );
        assert_eq!(
            conflict_name("file.tar.gz", &sha, SuffixForm::Short),
            "file.tar.lokr-ba7816bf.gz"
        );
        assert_eq!(
            conflict_name(".bashrc", &sha, SuffixForm::Short),
            ".bashrc.lokr-ba7816bf"
        );
        assert_eq!(
            conflict_name("a.dir/noext", &sha, SuffixForm::Short),
            "a.dir/noext.lokr-ba7816bf"
        );
        assert_eq!(
            conflict_name("x.pdf", &sha, SuffixForm::Full),
            format!("x.lokr-{}.pdf", sha.to_hex())
        );
    }

    #[test]
    fn free_name_inserts_and_same_content_dedupes() {
        let sha = Sha256Digest::of(b"incoming");
        let mut map = BTreeMap::new();
        assert_eq!(
            place_keep_both("a.pdf", &sha, slots(&map)).unwrap(),
            Placement::Insert { name: "a.pdf".into() }
        );
        map.insert("a.pdf".to_string(), Slot::File(sha));
        assert_eq!(
            place_keep_both("a.pdf", &sha, slots(&map)).unwrap(),
            Placement::Dedupe { name: "a.pdf".into() }
        );
    }

    #[test]
    fn conflict_name_second_collision() {
        let incoming = Sha256Digest::of(b"incoming");
        let other = Sha256Digest::of(b"other");
        let short = conflict_name("a.pdf", &incoming, SuffixForm::Short);
        let full = conflict_name("a.pdf", &incoming, SuffixForm::Full);
        let mut map = BTreeMap::new();
        map.insert("a.pdf".to_string(), Slot::File(other));

        // First collision: the short suffix.
        assert_eq!(
            place_keep_both("a.pdf", &incoming, slots(&map)).unwrap(),
            Placement::Insert { name: short.clone() }
        );

        // Second collision, occupant has the same hash: dedupe (a re-merge is idempotent).
        map.insert(short.clone(), Slot::File(incoming));
        assert_eq!(
            place_keep_both("a.pdf", &incoming, slots(&map)).unwrap(),
            Placement::Dedupe { name: short.clone() }
        );

        // Second collision, occupant has a different hash: the full 64-hex suffix.
        map.insert(short.clone(), Slot::File(other));
        assert_eq!(
            place_keep_both("a.pdf", &incoming, slots(&map)).unwrap(),
            Placement::Insert { name: full.clone() }
        );

        // Full-hash name taken by the same content: dedupe.
        map.insert(full.clone(), Slot::File(incoming));
        assert_eq!(
            place_keep_both("a.pdf", &incoming, slots(&map)).unwrap(),
            Placement::Dedupe { name: full.clone() }
        );

        // Full-hash name taken by different content: an error.
        map.insert(full.clone(), Slot::Dir);
        assert_eq!(
            place_keep_both("a.pdf", &incoming, slots(&map)),
            Err(CollisionError::FullHashNameTaken {
                name: "a.pdf".into(),
                full_name: full
            })
        );
    }
}
