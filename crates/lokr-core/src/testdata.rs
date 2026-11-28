//! Real-data test support (feature `testdata`, never in a release build): seeded generators, the
//! expected-tree model the tests compare against, and the default and stress corpora.
//!
//! - [`incompressible`]: SHA-256 in counter mode, `block_i = SHA-256(seed || i)`. Deterministic,
//!   unique per seed, and LZMA2 cannot shrink it, so every byte goes through the codec.
//! - [`compressible`]: seeded words, so LZMA2 does real work.
//! - [`Model`]: entry name -> [`ModelEntry`]. [`Model::first_difference`] compares two models both
//!   ways (kinds, bytes, missing and unexpected entries) and names the first differing entry and
//!   byte offset. An empty file and an empty dir are different kinds.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use crate::digest::Sha256Digest;

/// One entry of an expected tree.
#[derive(Clone, PartialEq, Eq)]
pub enum ModelEntry {
    File(Vec<u8>),
    Dir,
}

impl ModelEntry {
    fn kind(&self) -> &'static str {
        match self {
            Self::File(bytes) if bytes.is_empty() => "empty file",
            Self::File(_) => "file",
            Self::Dir => "dir",
        }
    }
}

impl fmt::Debug for ModelEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(bytes) => write!(f, "File({} bytes)", bytes.len()),
            Self::Dir => f.write_str("Dir"),
        }
    }
}

/// An expected tree: every entry by name, files with their bytes.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Model {
    entries: BTreeMap<String, ModelEntry>,
}

impl Model {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or replace the file `name`.
    pub fn file(&mut self, name: impl Into<String>, bytes: impl Into<Vec<u8>>) -> &mut Self {
        self.entries.insert(name.into(), ModelEntry::File(bytes.into()));
        self
    }

    /// Insert the directory `name`.
    pub fn dir(&mut self, name: impl Into<String>) -> &mut Self {
        self.entries.insert(name.into(), ModelEntry::Dir);
        self
    }

    pub fn remove(&mut self, name: &str) -> Option<ModelEntry> {
        self.entries.remove(name)
    }

    pub fn get(&self, name: &str) -> Option<&ModelEntry> {
        self.entries.get(name)
    }

    /// The bytes of file `name`; `None` for a dir or a missing name.
    pub fn bytes(&self, name: &str) -> Option<&[u8]> {
        match self.entries.get(name) {
            Some(ModelEntry::File(bytes)) => Some(bytes),
            _ => None,
        }
    }

    pub fn entries(&self) -> &BTreeMap<String, ModelEntry> {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Sum of every file's length.
    pub fn file_bytes(&self) -> u64 {
        self.entries
            .values()
            .map(|entry| match entry {
                ModelEntry::File(bytes) => bytes.len() as u64,
                ModelEntry::Dir => 0,
            })
            .sum()
    }

    /// Insert a dir entry for every proper prefix of an entry name that ends before a `/`: the
    /// tree a directory argument to `lokr add` stores, and the tree a checkout creates.
    pub fn add_parent_dirs(&mut self) -> &mut Self {
        let parents: Vec<String> = self
            .entries
            .keys()
            .flat_map(|name| name.match_indices('/').map(|(at, _)| name[..at].to_string()))
            .collect();
        for parent in parents {
            self.entries.entry(parent).or_insert(ModelEntry::Dir);
        }
        self
    }

    /// The first difference between `self` (expected) and `actual`, in name order, both ways:
    /// a missing entry, an unexpected one, a different kind, or the first differing byte offset.
    /// `None` when they are identical.
    pub fn first_difference(&self, actual: &Model) -> Option<String> {
        let mut names: Vec<&String> = self.entries.keys().chain(actual.entries.keys()).collect();
        names.sort();
        names.dedup();
        for name in names {
            let difference = match (self.entries.get(name), actual.entries.get(name)) {
                (Some(expected), None) => Some(format!("{name:?}: missing (expected {})", expected.kind())),
                (None, Some(found)) => Some(format!("{name:?}: unexpected {}", found.kind())),
                (Some(ModelEntry::File(expected)), Some(ModelEntry::File(found))) => {
                    first_differing_offset(expected, found).map(|offset| {
                        format!(
                            "{name:?}: bytes differ at offset {offset} (expected {} bytes, found {})",
                            expected.len(),
                            found.len()
                        )
                    })
                }
                (Some(ModelEntry::Dir), Some(ModelEntry::Dir)) | (None, None) => None,
                (Some(expected), Some(found)) => Some(format!(
                    "{name:?}: expected {}, found {}",
                    expected.kind(),
                    found.kind()
                )),
            };
            if difference.is_some() {
                return difference;
            }
        }
        None
    }
}

/// The first offset at which `a` and `b` differ, a length difference included.
fn first_differing_offset(a: &[u8], b: &[u8]) -> Option<usize> {
    match a.iter().zip(b).position(|(x, y)| x != y) {
        Some(offset) => Some(offset),
        None if a.len() != b.len() => Some(a.len().min(b.len())),
        None => None,
    }
}

/// `len` incompressible bytes: `SHA-256(seed || i)` for `i = 0, 1, ...` (`i` as 8 little-endian
/// bytes), concatenated and cut to `len`.
pub fn incompressible(seed: &str, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut input = Vec::with_capacity(seed.len() + 8);
    let mut counter: u64 = 0;
    while out.len() < len {
        input.clear();
        input.extend_from_slice(seed.as_bytes());
        input.extend_from_slice(&counter.to_le_bytes());
        let block = Sha256Digest::of(&input);
        let take = (len - out.len()).min(block.as_bytes().len());
        out.extend_from_slice(&block.as_bytes()[..take]);
        counter += 1;
    }
    out
}

const WORDS: [&str; 32] = [
    "locker",
    "archive",
    "statement",
    "invoice",
    "harbor",
    "lantern",
    "granite",
    "orchid",
    "quarry",
    "ember",
    "basalt",
    "meadow",
    "copper",
    "willow",
    "summit",
    "cobalt",
    "ledger",
    "receipt",
    "tax",
    "return",
    "policy",
    "deed",
    "lease",
    "payslip",
    "passport",
    "visa",
    "warranty",
    "manual",
    "letter",
    "notice",
    "budget",
    "plan",
];

/// `len` bytes of seeded words, twelve to a line: text LZMA2 compresses well.
pub fn compressible(seed: &str, len: usize) -> Vec<u8> {
    let picks = incompressible(seed, len / 4 + 1);
    let mut out = Vec::with_capacity(len + 16);
    for (i, pick) in picks.iter().enumerate() {
        if out.len() >= len {
            break;
        }
        out.extend_from_slice(WORDS[usize::from(*pick) % WORDS.len()].as_bytes());
        out.push(if i % 12 == 11 { b'\n' } else { b' ' });
    }
    out.truncate(len);
    out
}

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;

/// The default corpus, about 9.5 MiB under `corpus/`, every parent directory an entry:
///
/// - `corpus/sizes/`: incompressible files of 0, 1, 4095, 65535, 65536, 65537, 1 MiB + 7 and
///   8 MiB + 3 bytes, and 300 KiB of compressible words
/// - `corpus/small/`: 40 small files of distinct content across 3 directory levels
/// - `corpus/empty-dir`
/// - `corpus/names/`: a space, a non-ASCII name, a leading dot, and `report[1].pdf` beside
///   `report1.pdf`
/// - `corpus/long/`: one 255-byte file name (the ext4 limit)
/// - `corpus/deep/`: one file 32 directories deep
pub fn default_corpus() -> Model {
    let mut model = Model::new();
    for (name, len) in [
        ("zero.bin", 0),
        ("one.bin", 1),
        ("4095.bin", 4095),
        ("65535.bin", 65_535),
        ("65536.bin", 65_536),
        ("65537.bin", 65_537),
        ("1mib-plus-7.bin", MIB + 7),
        ("8mib-plus-3.bin", 8 * MIB + 3),
    ] {
        let name = format!("corpus/sizes/{name}");
        let bytes = incompressible(&name, len);
        model.file(name, bytes);
    }
    model.file(
        "corpus/sizes/words-300k.txt",
        compressible("corpus/sizes/words-300k.txt", 300 * KIB),
    );
    for (dir, count) in [
        ("corpus/small", 14),
        ("corpus/small/level2", 13),
        ("corpus/small/level2/level3", 13),
    ] {
        for i in 0..count {
            let name = format!("{dir}/note-{i:02}.txt");
            let bytes = compressible(&name, 40 + i * 37);
            model.file(name, bytes);
        }
    }
    model.dir("corpus/empty-dir");
    for name in [
        "with space.pdf",
        "résumé.pdf",
        ".hidden.pdf",
        "report[1].pdf",
        "report1.pdf",
    ] {
        let name = format!("corpus/names/{name}");
        let bytes = incompressible(&name, 2000);
        model.file(name, bytes);
    }
    let long = format!("corpus/long/{}.pdf", "l".repeat(crate::names::NAME_MAX - 4));
    let bytes = incompressible(&long, 3000);
    model.file(long, bytes);
    let deep: Vec<String> = (1..=32).map(|level| format!("d{level:02}")).collect();
    let deep = format!("corpus/deep/{}/leaf.txt", deep.join("/"));
    let bytes = compressible(&deep, 500);
    model.file(deep, bytes);
    model.add_parent_dirs();
    model
}

/// The stress corpus under `stress/`, every parent directory an entry: `stress/big/incompressible.bin`
/// of `large_len + 1` bytes, `stress/big/words.txt` of `large_len` compressible bytes, and 5,000
/// files of 1-4 KiB across 50 directories under `stress/many/`. The stress suite picks
/// `large_len`.
pub fn stress_corpus(large_len: usize) -> Model {
    let mut model = Model::new();
    model.file(
        "stress/big/incompressible.bin",
        incompressible("stress/big/incompressible.bin", large_len + 1),
    );
    model.file("stress/big/words.txt", compressible("stress/big/words.txt", large_len));
    for i in 0..5000 {
        let name = format!("stress/many/d{:02}/f{i:04}.bin", i % 50);
        let len = KIB + (i * 613) % (3 * KIB + 1);
        let bytes = incompressible(&name, len);
        model.file(name, bytes);
    }
    model.add_parent_dirs();
    model
}

/// Create every entry of `model` under `root` (an existing directory).
pub fn write_tree(root: &Path, model: &Model) -> io::Result<()> {
    for (name, entry) in model.entries() {
        let path = root.join(name);
        match entry {
            ModelEntry::Dir => fs::create_dir_all(&path)?,
            ModelEntry::File(bytes) => {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&path, bytes)?;
            }
        }
    }
    Ok(())
}

/// Every file and directory under `root` (not `root` itself), named by its path under `root`. A
/// symlink or any other file type is an error, never followed or skipped.
pub fn read_tree(root: &Path) -> io::Result<Model> {
    let mut model = Model::new();
    read_tree_into(root, "", &mut model)?;
    Ok(model)
}

fn read_tree_into(dir: &Path, prefix: &str, model: &mut Model) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_name = entry.file_name();
        let file_name = file_name.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is not UTF-8", entry.path().display()),
            )
        })?;
        let name = if prefix.is_empty() {
            file_name.to_string()
        } else {
            format!("{prefix}/{file_name}")
        };
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            model.dir(name.clone());
            read_tree_into(&entry.path(), &name, model)?;
        } else if file_type.is_file() {
            model.file(name, fs::read(entry.path())?);
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is neither a file nor a directory", entry.path().display()),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn incompressible_is_deterministic_unique_and_exact_length() {
        assert_eq!(incompressible("a", 100), incompressible("a", 100));
        assert_ne!(incompressible("a", 100), incompressible("b", 100));
        assert_eq!(incompressible("a", 0), Vec::<u8>::new());
        assert_eq!(incompressible("a", 33).len(), 33);
        // A prefix of a longer stream: the counter, not the length, picks each block.
        assert_eq!(incompressible("a", 100)[..33], incompressible("a", 33)[..]);
        // No repeated 32-byte block in 1 MiB: a shifted or duplicated chunk would not compare equal.
        let data = incompressible("a", MIB);
        let blocks: BTreeSet<&[u8]> = data.chunks(32).collect();
        assert_eq!(blocks.len(), MIB / 32);
    }

    #[test]
    fn compressible_is_words_of_exact_length() {
        let text = compressible("w", 5000);
        assert_eq!(text.len(), 5000);
        assert_eq!(text, compressible("w", 5000));
        assert_ne!(text, compressible("v", 5000));
        let text = std::str::from_utf8(&text).unwrap();
        assert!(
            text.split_whitespace()
                .all(|w| WORDS.iter().any(|word| word.starts_with(w)))
        );
        assert!(compressible("w", 0).is_empty());
    }

    #[test]
    fn default_corpus_has_the_planned_shape() {
        let model = default_corpus();
        for (name, len) in [
            ("corpus/sizes/zero.bin", 0),
            ("corpus/sizes/65537.bin", 65_537),
            ("corpus/sizes/1mib-plus-7.bin", MIB + 7),
            ("corpus/sizes/8mib-plus-3.bin", 8 * MIB + 3),
            ("corpus/sizes/words-300k.txt", 300 * KIB),
        ] {
            assert_eq!(model.bytes(name).map(<[u8]>::len), Some(len), "{name}");
        }
        assert_eq!(model.get("corpus/empty-dir"), Some(&ModelEntry::Dir));
        for name in [
            "résumé.pdf",
            ".hidden.pdf",
            "report[1].pdf",
            "report1.pdf",
            "with space.pdf",
        ] {
            assert!(model.bytes(&format!("corpus/names/{name}")).is_some(), "{name}");
        }
        let small = model
            .entries()
            .keys()
            .filter(|n| n.starts_with("corpus/small/") && n.ends_with(".txt"));
        assert_eq!(small.count(), 40);
        let longest = model
            .entries()
            .keys()
            .filter_map(|n| n.rsplit('/').next())
            .map(str::len)
            .max();
        assert_eq!(longest, Some(crate::names::NAME_MAX));
        let is_level = |segment: &str| {
            segment.len() == 3 && segment.starts_with('d') && segment[1..].bytes().all(|b| b.is_ascii_digit())
        };
        let deepest = model
            .entries()
            .keys()
            .map(|n| n.split('/').filter(|s| is_level(s)).count())
            .max();
        assert_eq!(deepest, Some(32));
        // Every file's content is distinct (empty excepted), and every parent is a dir entry.
        let mut seen = BTreeSet::new();
        for (name, entry) in model.entries() {
            if let ModelEntry::File(bytes) = entry
                && !bytes.is_empty()
            {
                assert!(seen.insert(bytes.clone()), "{name} repeats another file's bytes");
            }
            if let Some((parent, _)) = name.rsplit_once('/') {
                assert_eq!(model.get(parent), Some(&ModelEntry::Dir), "{parent}");
            }
        }
        let total = model.file_bytes();
        // 8 MiB + 1 MiB + 300 KiB + the 64 KiB files + small files: about 9.5 MiB.
        assert!((9 * MIB as u64..10 * MIB as u64).contains(&total), "{total} bytes");
    }

    #[test]
    fn stress_corpus_has_two_large_files_and_5000_small_ones() {
        let model = stress_corpus(4096);
        assert_eq!(
            model.bytes("stress/big/incompressible.bin").map(<[u8]>::len),
            Some(4097)
        );
        assert_eq!(model.bytes("stress/big/words.txt").map(<[u8]>::len), Some(4096));
        let many: Vec<&[u8]> = model
            .entries()
            .iter()
            .filter(|(name, _)| name.starts_with("stress/many/d"))
            .filter_map(|(_, entry)| match entry {
                ModelEntry::File(bytes) => Some(bytes.as_slice()),
                ModelEntry::Dir => None,
            })
            .collect();
        assert_eq!(many.len(), 5000);
        assert!(many.iter().all(|b| (KIB..=4 * KIB).contains(&b.len())));
        let dirs = model
            .entries()
            .iter()
            .filter(|(name, entry)| name.starts_with("stress/many/") && **entry == ModelEntry::Dir);
        assert_eq!(dirs.count(), 50);
    }

    #[test]
    fn first_difference_names_the_entry_and_offset_both_ways() {
        let mut expected = Model::new();
        expected.file("a", b"hello".to_vec()).dir("d").file("e", Vec::new());
        assert_eq!(expected.first_difference(&expected.clone()), None);

        let mut flipped = expected.clone();
        flipped.file("a", b"help!".to_vec());
        let shown = expected.first_difference(&flipped).unwrap();
        assert!(shown.contains("\"a\"") && shown.contains("offset 3"), "{shown}");

        let mut longer = expected.clone();
        longer.file("a", b"hello!".to_vec());
        assert!(expected.first_difference(&longer).unwrap().contains("offset 5"));

        let mut missing = expected.clone();
        missing.remove("d");
        assert!(expected.first_difference(&missing).unwrap().contains("\"d\": missing"));
        assert!(
            missing
                .first_difference(&expected)
                .unwrap()
                .contains("\"d\": unexpected dir")
        );

        // An empty file and an empty dir are different kinds.
        let mut swapped = expected.clone();
        swapped.dir("e");
        let shown = expected.first_difference(&swapped).unwrap();
        assert_eq!(shown, "\"e\": expected empty file, found dir");
    }

    #[test]
    fn add_parent_dirs_adds_every_proper_prefix() {
        let mut model = Model::new();
        model.file("a/b/c.txt", b"x".to_vec()).file("top.txt", b"y".to_vec());
        model.add_parent_dirs();
        let names: Vec<&str> = model.entries().keys().map(String::as_str).collect();
        assert_eq!(names, vec!["a", "a/b", "a/b/c.txt", "top.txt"]);
    }

    #[test]
    fn write_tree_then_read_tree_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = Model::new();
        model
            .file("x/y.bin", incompressible("y", 70_000))
            .file("x/empty", Vec::new())
            .dir("hollow");
        model.add_parent_dirs();
        write_tree(dir.path(), &model).unwrap();
        assert_eq!(model.first_difference(&read_tree(dir.path()).unwrap()), None);
    }

    #[test]
    fn read_tree_refuses_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("/etc/passwd", dir.path().join("link")).unwrap();
        let err = read_tree(dir.path()).unwrap_err();
        assert!(err.to_string().contains("neither a file nor a directory"), "{err}");
    }
}
