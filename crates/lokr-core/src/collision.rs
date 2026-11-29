//! Keep-both collision naming (merge, and checkout write-back when the archive entry also
//! changed): the incoming entry is renamed `<stem>.lokr-<first 8 hex of sha256><.ext>`. The rename
//! is deterministic, so a re-merge dedupes. When that name is also taken by different content the
//! full 64-hex digest is used, and when that is taken too it is an error before anything is
//! written. A renamed last segment never exceeds [`NAME_MAX`]: the stem is cut at a UTF-8
//! boundary to make room, and the hex keeps cut names distinct.

use thiserror::Error;

use crate::digest::Sha256Digest;
use crate::names::NAME_MAX;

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
/// path segment is renamed; a leading dot (`.bashrc`) is part of the stem, not an extension. When
/// the renamed segment would exceed [`NAME_MAX`] bytes, the stem is cut at a UTF-8 boundary until
/// it fits; an extension too long to leave room is cut from its end the same way.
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
    let marker = format!(".lokr-{hex}");
    let room = NAME_MAX.saturating_sub(marker.len());
    let ext = cut_to(ext, room);
    let stem = cut_to(stem, room - ext.len());
    format!("{dir}{stem}{marker}{ext}")
}

/// The longest prefix of `text` of at most `max` bytes that ends on a char boundary.
fn cut_to(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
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
    fn conflict_name_cuts_a_long_stem_to_fit_name_max() {
        let sha = Sha256Digest::of(b"abc");
        let long = format!("dir/{}.pdf", "a".repeat(NAME_MAX - 4));
        for form in [SuffixForm::Short, SuffixForm::Full] {
            let renamed = conflict_name(&long, &sha, form);
            let segment = renamed.strip_prefix("dir/").unwrap();
            assert_eq!(segment.len(), NAME_MAX, "{form:?}: {renamed}");
            assert!(segment.ends_with(".pdf"), "{renamed}");
            assert!(segment.contains(&format!(".lokr-{}", sha.short_hex())), "{renamed}");
        }
        // A multi-byte stem is cut on a char boundary, never through a char.
        let wide = format!("{}.txt", "é".repeat(NAME_MAX / 2));
        let renamed = conflict_name(&wide, &sha, SuffixForm::Short);
        assert!(renamed.len() <= NAME_MAX, "{} bytes", renamed.len());
        assert!(
            renamed.ends_with(&format!(".lokr-{}.txt", sha.short_hex())),
            "{renamed}"
        );
        // Two digests give two cut names.
        let other = conflict_name(&long, &Sha256Digest::of(b"other"), SuffixForm::Short);
        assert_ne!(conflict_name(&long, &sha, SuffixForm::Short), other);
        // An extension that leaves no room is cut too; the marker stays whole.
        let all_ext = format!("a.{}", "x".repeat(NAME_MAX));
        let renamed = conflict_name(&all_ext, &sha, SuffixForm::Full);
        assert_eq!(renamed.len(), NAME_MAX);
        assert!(renamed.starts_with(&format!(".lokr-{}", sha.to_hex())), "{renamed}");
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
