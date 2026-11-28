//! Real-data test support (feature `testdata`, never in a release build): seeded generators, the
//! expected-tree model the tests compare against, and the default and stress corpora.
//!
//! - [`incompressible`]: SHA-256 in counter mode, `block_i = SHA-256(seed || i)`. Deterministic,
//!   unique per seed, and LZMA2 cannot shrink it, so every byte goes through the codec.
//! - [`compressible`]: seeded words, so LZMA2 does real work.
//! - [`Generated`]: a file kept as its seed and length, regenerated in 1 MiB chunks whenever it is
//!   written or compared, so a 1 GiB stress file is never held whole in the test process.
//! - [`Model`]: entry name -> [`ModelEntry`]. [`Model::first_difference`], [`tree_difference`] and
//!   [`Comparison`] compare an expected tree to what was found, both ways (kinds, bytes, missing
//!   and unexpected entries), streaming, and name the first differing entry and byte offset. An
//!   empty file and an empty dir are different kinds.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

use crate::digest::Sha256Digest;

/// The chunk a [`Generated`] file is regenerated and compared in.
pub const CHUNK: usize = 1024 * 1024;

/// One entry of an expected tree.
#[derive(Clone, PartialEq, Eq)]
pub enum ModelEntry {
    File(Vec<u8>),
    /// A file regenerated from its seed whenever it is read, never held whole.
    Generated(Generated),
    Dir,
}

impl ModelEntry {
    fn kind(&self) -> &'static str {
        kind_of(self.file_len())
    }

    /// A file's length; `None` for a dir.
    pub fn file_len(&self) -> Option<u64> {
        match self {
            Self::File(bytes) => Some(bytes.len() as u64),
            Self::Generated(generated) => Some(generated.len()),
            Self::Dir => None,
        }
    }

    /// A file's bytes as a stream; `None` for a dir.
    pub fn reader(&self) -> Option<Box<dyn Read + '_>> {
        match self {
            Self::File(bytes) => Some(Box::new(bytes.as_slice())),
            Self::Generated(generated) => Some(Box::new(generated.reader())),
            Self::Dir => None,
        }
    }

    /// How `actual`, found at `name`, differs from this expected entry: a different kind, or the
    /// first differing byte offset, compared in [`CHUNK`]s. `None` when they are the same.
    pub fn difference(&self, name: &str, actual: Actual<'_>) -> io::Result<Option<String>> {
        let expected_len = self.file_len();
        match (self.reader(), actual) {
            (None, Actual::Dir) => Ok(None),
            (Some(mut expected), Actual::File { len, data }) => {
                Ok(stream_difference(&mut expected, data)?.map(|offset| {
                    format!(
                        "{name:?}: bytes differ at offset {offset} (expected {} bytes, found {len})",
                        expected_len.unwrap_or(0)
                    )
                }))
            }
            (_, actual) => Ok(Some(format!(
                "{name:?}: expected {}, found {}",
                self.kind(),
                actual.kind()
            ))),
        }
    }
}

fn kind_of(len: Option<u64>) -> &'static str {
    match len {
        Some(0) => "empty file",
        Some(_) => "file",
        None => "dir",
    }
}

impl fmt::Debug for ModelEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(bytes) => write!(f, "File({} bytes)", bytes.len()),
            Self::Generated(generated) => write!(f, "{generated:?}"),
            Self::Dir => f.write_str("Dir"),
        }
    }
}

/// What a tree or an archive holds at one name, for [`ModelEntry::difference`] and
/// [`Comparison::visit`].
pub enum Actual<'a> {
    Dir,
    File { len: u64, data: &'a mut dyn Read },
}

impl Actual<'_> {
    fn kind(&self) -> &'static str {
        match self {
            Self::Dir => kind_of(None),
            Self::File { len, .. } => kind_of(Some(*len)),
        }
    }
}

/// The bytes a [`Generated`] file is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// [`incompressible`]
    Incompressible,
    /// [`compressible`]
    Compressible,
}

/// A file of `len` bytes of `style` from `seed`, with single bytes replaced or appended by
/// [`Generated::set_byte`] and [`Generated::push`]. Its bytes exist only while a
/// [`GeneratedReader`] streams them.
#[derive(Clone, PartialEq, Eq)]
pub struct Generated {
    style: Style,
    seed: String,
    len: u64,
    patches: BTreeMap<u64, u8>,
}

impl Generated {
    pub fn new(style: Style, seed: impl Into<String>, len: u64) -> Self {
        Self {
            style,
            seed: seed.into(),
            len,
            patches: BTreeMap::new(),
        }
    }

    pub fn incompressible(seed: impl Into<String>, len: u64) -> Self {
        Self::new(Style::Incompressible, seed, len)
    }

    pub fn compressible(seed: impl Into<String>, len: u64) -> Self {
        Self::new(Style::Compressible, seed, len)
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The byte at `offset` becomes `byte`. Panics past the end: an edit outside the file is a
    /// test bug.
    pub fn set_byte(&mut self, offset: u64, byte: u8) {
        assert!(offset < self.len, "offset {offset} is past the end of {self:?}");
        self.patches.insert(offset, byte);
    }

    /// Append `byte`.
    pub fn push(&mut self, byte: u8) {
        self.patches.insert(self.len, byte);
        self.len += 1;
    }

    /// The bytes, streamed.
    pub fn reader(&self) -> GeneratedReader<'_> {
        let source = match self.style {
            Style::Incompressible => Source::Incompressible(Counter::new(&self.seed)),
            Style::Compressible => Source::Compressible(Words::new(&self.seed)),
        };
        GeneratedReader {
            source,
            patches: &self.patches,
            pos: 0,
            len: self.len,
        }
    }

    /// Every byte in memory: for small files only.
    pub fn to_vec(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(usize::try_from(self.len).unwrap_or(0));
        self.reader()
            .read_to_end(&mut out)
            .expect("a generated stream does not fail");
        out
    }
}

impl fmt::Debug for Generated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Generated({:?} {:?}, {} bytes, {} patched)",
            self.style,
            self.seed,
            self.len,
            self.patches.len()
        )
    }
}

/// Streams a [`Generated`] file's bytes, patches applied.
pub struct GeneratedReader<'a> {
    source: Source,
    patches: &'a BTreeMap<u64, u8>,
    pos: u64,
    len: u64,
}

impl Read for GeneratedReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.len - self.pos;
        let n = usize::try_from(left).map_or(buf.len(), |left| left.min(buf.len()));
        let out = &mut buf[..n];
        match &mut self.source {
            Source::Incompressible(counter) => counter.fill(out),
            Source::Compressible(words) => words.fill(out),
        }
        let end = self.pos + n as u64;
        for (offset, byte) in self.patches.range(self.pos..end) {
            out[usize::try_from(offset - self.pos).expect("within the buffer")] = *byte;
        }
        self.pos = end;
        Ok(n)
    }
}

enum Source {
    Incompressible(Counter),
    Compressible(Words),
}

/// The endless stream `SHA-256(seed || 0) || SHA-256(seed || 1) || ...`, the counter as 8
/// little-endian bytes.
struct Counter {
    input: Vec<u8>,
    seed_len: usize,
    counter: u64,
    block: [u8; 32],
    used: usize,
}

impl Counter {
    fn new(seed: &str) -> Self {
        let mut input = Vec::with_capacity(seed.len() + 8);
        input.extend_from_slice(seed.as_bytes());
        Self {
            input,
            seed_len: seed.len(),
            counter: 0,
            block: [0; 32],
            used: 32,
        }
    }

    fn refill(&mut self) {
        self.input.truncate(self.seed_len);
        self.input.extend_from_slice(&self.counter.to_le_bytes());
        self.block = *Sha256Digest::of(&self.input).as_bytes();
        self.counter += 1;
        self.used = 0;
    }

    fn fill(&mut self, mut out: &mut [u8]) {
        while !out.is_empty() {
            if self.used == self.block.len() {
                self.refill();
            }
            let take = out.len().min(self.block.len() - self.used);
            out[..take].copy_from_slice(&self.block[self.used..self.used + take]);
            self.used += take;
            out = &mut out[take..];
        }
    }

    fn next_byte(&mut self) -> u8 {
        let mut byte = [0];
        self.fill(&mut byte);
        byte[0]
    }
}

/// Seeded words, twelve to a line: each byte of the seed's [`Counter`] picks the next word.
struct Words {
    picks: Counter,
    word: Vec<u8>,
    used: usize,
    index: u64,
}

impl Words {
    fn new(seed: &str) -> Self {
        Self {
            picks: Counter::new(seed),
            word: Vec::with_capacity(16),
            used: 0,
            index: 0,
        }
    }

    fn fill(&mut self, mut out: &mut [u8]) {
        while !out.is_empty() {
            if self.used == self.word.len() {
                let pick = self.picks.next_byte();
                self.word.clear();
                self.word
                    .extend_from_slice(WORDS[usize::from(pick) % WORDS.len()].as_bytes());
                self.word.push(if self.index % 12 == 11 { b'\n' } else { b' ' });
                self.index += 1;
                self.used = 0;
            }
            let take = out.len().min(self.word.len() - self.used);
            out[..take].copy_from_slice(&self.word[self.used..self.used + take]);
            self.used += take;
            out = &mut out[take..];
        }
    }
}

/// Read until `buf` is full or the stream ends; returns how many bytes were read.
fn read_full(reader: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// The first offset at which the two streams differ, a length difference included, compared in
/// [`CHUNK`]s. `None` when they are identical.
pub fn stream_difference(expected: &mut dyn Read, actual: &mut dyn Read) -> io::Result<Option<u64>> {
    let mut want = vec![0u8; CHUNK];
    let mut got = vec![0u8; CHUNK];
    let mut offset = 0u64;
    loop {
        let wanted = read_full(expected, &mut want)?;
        let gotten = read_full(actual, &mut got)?;
        if let Some(at) = want[..wanted].iter().zip(&got[..gotten]).position(|(x, y)| x != y) {
            return Ok(Some(offset + at as u64));
        }
        if wanted != gotten {
            return Ok(Some(offset + wanted.min(gotten) as u64));
        }
        if wanted == 0 {
            return Ok(None);
        }
        offset += wanted as u64;
    }
}

/// A two-way comparison of an expected [`Model`] with entries visited one at a time, e.g. while
/// an archive is decoded. Every difference is kept by name; [`Comparison::finish`] reports the
/// first in name order, so the result does not depend on the order entries were visited in.
pub struct Comparison<'m> {
    model: &'m Model,
    seen: BTreeSet<String>,
    differences: BTreeMap<String, String>,
}

impl Comparison<'_> {
    /// Compare the entry found at `name`. A name visited twice is a difference.
    pub fn visit(&mut self, name: &str, actual: Actual<'_>) -> io::Result<()> {
        if !self.seen.insert(name.to_string()) {
            self.differences
                .entry(name.to_string())
                .or_insert_with(|| format!("{name:?}: found more than once"));
            return Ok(());
        }
        let difference = match self.model.get(name) {
            Some(expected) => expected.difference(name, actual)?,
            None => Some(format!("{name:?}: unexpected {}", actual.kind())),
        };
        if let Some(difference) = difference {
            self.differences.insert(name.to_string(), difference);
        }
        Ok(())
    }

    /// The first difference in name order, a never-visited expected entry included.
    pub fn finish(mut self) -> Option<String> {
        for (name, expected) in self.model.entries() {
            if !self.seen.contains(name) {
                self.differences.insert(
                    name.clone(),
                    format!("{name:?}: missing (expected {})", expected.kind()),
                );
            }
        }
        self.differences.into_values().next()
    }
}

/// An expected tree: every entry by name, files with their bytes or their generator.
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

    /// Insert or replace the generated file `name`.
    pub fn generated(&mut self, name: impl Into<String>, generated: Generated) -> &mut Self {
        self.entries.insert(name.into(), ModelEntry::Generated(generated));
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

    /// Keep only the entries `keep` accepts.
    pub fn retain(&mut self, mut keep: impl FnMut(&str, &ModelEntry) -> bool) -> &mut Self {
        self.entries.retain(|name, entry| keep(name, entry));
        self
    }

    pub fn get(&self, name: &str) -> Option<&ModelEntry> {
        self.entries.get(name)
    }

    /// The bytes of the in-memory file `name`; `None` for a generated file, a dir or a missing name.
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
        self.entries.values().filter_map(ModelEntry::file_len).sum()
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

    /// Start a two-way comparison of this expected tree with entries visited one at a time.
    pub fn compare(&self) -> Comparison<'_> {
        Comparison {
            model: self,
            seen: BTreeSet::new(),
            differences: BTreeMap::new(),
        }
    }

    /// The first difference between `self` (expected) and `actual`, in name order, both ways:
    /// a missing entry, an unexpected one, a different kind, or the first differing byte offset.
    /// `None` when they are identical.
    pub fn first_difference(&self, actual: &Model) -> Option<String> {
        let mut comparison = self.compare();
        for (name, entry) in actual.entries() {
            let found = match (entry.file_len(), entry.reader()) {
                (Some(len), Some(mut data)) => comparison.visit(name, Actual::File { len, data: &mut data }),
                _ => comparison.visit(name, Actual::Dir),
            };
            found.expect("an in-memory model does not fail to read");
        }
        comparison.finish()
    }
}

/// `len` incompressible bytes: `SHA-256(seed || i)` for `i = 0, 1, ...` (`i` as 8 little-endian
/// bytes), concatenated and cut to `len`.
pub fn incompressible(seed: &str, len: usize) -> Vec<u8> {
    Generated::incompressible(seed, len as u64).to_vec()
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
    Generated::compressible(seed, len as u64).to_vec()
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

/// The stress corpus under `stress/`, every parent directory an entry, sized like a phone's files
/// (Pixel defaults: a photo is 2-5 MB, a text or PDF 1 KB-10 MB, 1080p30 video about 120 MB a
/// minute):
///
/// - `stress/big/video.bin`: `large_len` incompressible bytes, the video (the stress suite picks
///   `large_len`, by default 30 minutes of video)
/// - `stress/big/document.txt`: 10 MiB of compressible words, the largest realistic text
/// - `stress/photos/`: 20 incompressible photos of 2-5 MiB
/// - `stress/notes/`: 5 compressible text notes of 1-4 KiB
/// - `stress/many/`: 5,000 in-memory files of 1-4 KiB across 50 directories, the count axis (the
///   open-file limit and the rm reply cap), not a byte axis
///
/// Every file but the 5,000 is [`Generated`], so the model holds no large bytes.
pub fn stress_corpus(large_len: u64) -> Model {
    let mut model = Model::new();
    model.generated(STRESS_VIDEO, Generated::incompressible(STRESS_VIDEO, large_len));
    model.generated(
        "stress/big/document.txt",
        Generated::compressible("stress/big/document.txt", 10 * MIB as u64),
    );
    for i in 0..20u64 {
        let name = format!("stress/photos/IMG_{i:04}.jpg");
        let len = 2 * MIB as u64 + (i * 157 * KIB as u64) % (3 * MIB as u64 + 1);
        model.generated(name.clone(), Generated::incompressible(name, len));
    }
    for i in 0..5u64 {
        let name = format!("stress/notes/note-{i}.txt");
        let len = KIB as u64 + i * 700;
        model.generated(name.clone(), Generated::compressible(name, len));
    }
    for i in 0..5000 {
        let name = format!("stress/many/d{:02}/f{i:04}.bin", i % 50);
        let len = KIB + (i * 613) % (3 * KIB + 1);
        let bytes = incompressible(&name, len);
        model.file(name, bytes);
    }
    model.add_parent_dirs();
    model
}

/// The video of [`stress_corpus`].
pub const STRESS_VIDEO: &str = "stress/big/video.bin";

/// Create every entry of `model` under `root` (an existing directory). A generated file is
/// streamed to disk, never held whole.
pub fn write_tree(root: &Path, model: &Model) -> io::Result<()> {
    for (name, entry) in model.entries() {
        let path = root.join(name);
        match entry.reader() {
            None => fs::create_dir_all(&path)?,
            Some(mut data) => {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                io::copy(&mut data, &mut fs::File::create(&path)?)?;
            }
        }
    }
    Ok(())
}

/// The first difference between the tree under `root` (not `root` itself) and `model`, both ways,
/// in name order; `None` when they are identical. Files are streamed in [`CHUNK`]s, never read
/// whole. A symlink or any other file type is an error, never followed or skipped.
pub fn tree_difference(root: &Path, model: &Model) -> io::Result<Option<String>> {
    let mut comparison = model.compare();
    compare_tree_into(root, "", &mut comparison)?;
    Ok(comparison.finish())
}

fn compare_tree_into(dir: &Path, prefix: &str, comparison: &mut Comparison<'_>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = child_name(&entry, prefix)?;
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            comparison.visit(&name, Actual::Dir)?;
            compare_tree_into(&entry.path(), &name, comparison)?;
        } else if file_type.is_file() {
            let mut file = fs::File::open(entry.path())?;
            let len = file.metadata()?.len();
            comparison.visit(&name, Actual::File { len, data: &mut file })?;
        } else {
            return Err(neither_file_nor_dir(&entry.path()));
        }
    }
    Ok(())
}

/// `entry`'s name under the tree root: `prefix/file_name`. A non-UTF-8 name is an error.
fn child_name(entry: &fs::DirEntry, prefix: &str) -> io::Result<String> {
    let file_name = entry.file_name();
    let file_name = file_name.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not UTF-8", entry.path().display()),
        )
    })?;
    Ok(if prefix.is_empty() {
        file_name.to_string()
    } else {
        format!("{prefix}/{file_name}")
    })
}

fn neither_file_nor_dir(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{} is neither a file nor a directory", path.display()),
    )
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
        let name = child_name(&entry, prefix)?;
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            model.dir(name.clone());
            read_tree_into(&entry.path(), &name, model)?;
        } else if file_type.is_file() {
            model.file(name, fs::read(entry.path())?);
        } else {
            return Err(neither_file_nor_dir(&entry.path()));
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
    fn stress_corpus_has_phone_sized_files_and_5000_small_ones() {
        let model = stress_corpus(4096);
        let video = model.get(STRESS_VIDEO).unwrap();
        assert!(matches!(video, ModelEntry::Generated(_)), "{video:?}");
        assert_eq!(video.file_len(), Some(4096));
        let document = model.get("stress/big/document.txt").unwrap();
        assert!(matches!(document, ModelEntry::Generated(_)), "{document:?}");
        assert_eq!(document.file_len(), Some(10 * MIB as u64));
        let photos: Vec<u64> = model
            .entries()
            .iter()
            .filter(|(name, _)| name.starts_with("stress/photos/"))
            .filter_map(|(_, entry)| entry.file_len())
            .collect();
        assert_eq!(photos.len(), 20);
        assert!(
            photos.iter().all(|len| (2 * MIB as u64..=5 * MIB as u64).contains(len)),
            "{photos:?}"
        );
        let notes: Vec<u64> = model
            .entries()
            .iter()
            .filter(|(name, _)| name.starts_with("stress/notes/"))
            .filter_map(|(_, entry)| entry.file_len())
            .collect();
        assert_eq!(notes.len(), 5);
        assert!(
            notes.iter().all(|len| (KIB as u64..=4 * KIB as u64).contains(len)),
            "{notes:?}"
        );
        let many: Vec<&[u8]> = model
            .entries()
            .iter()
            .filter(|(name, _)| name.starts_with("stress/many/d"))
            .filter_map(|(name, _)| model.bytes(name))
            .collect();
        assert_eq!(many.len(), 5000);
        assert!(many.iter().all(|b| (KIB..=4 * KIB).contains(&b.len())));
        let dirs = model
            .entries()
            .iter()
            .filter(|(name, entry)| name.starts_with("stress/many/") && **entry == ModelEntry::Dir);
        assert_eq!(dirs.count(), 50);
    }

    /// The word generator as first written, materialized: the streamed one must give the same bytes.
    fn compressible_as_first_written(seed: &str, len: usize) -> Vec<u8> {
        let picks = incompressible(seed, len / 4 + 1);
        let mut out = Vec::new();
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

    #[test]
    fn compressible_streams_the_words_it_always_picked() {
        for len in [0, 1, 5, 4096, 70_001] {
            assert_eq!(compressible("w", len), compressible_as_first_written("w", len), "{len}");
        }
    }

    #[test]
    fn a_generated_stream_read_in_odd_pieces_is_the_whole() {
        for generated in [
            Generated::incompressible("g", 100_003),
            Generated::compressible("g", 100_003),
        ] {
            let whole = generated.to_vec();
            assert_eq!(whole.len(), 100_003);
            let mut reader = generated.reader();
            let mut pieces = Vec::new();
            let mut buf = [0u8; 777];
            loop {
                let n = reader.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                pieces.extend_from_slice(&buf[..n]);
            }
            assert_eq!(pieces, whole, "{generated:?}");
        }
        assert_eq!(Generated::incompressible("g", 64).to_vec(), incompressible("g", 64));
    }

    #[test]
    fn set_byte_and_push_patch_the_stream() {
        let mut generated = Generated::incompressible("p", 10);
        let mut expected = incompressible("p", 10);
        generated.set_byte(4, expected[4] ^ 0xFF);
        expected[4] ^= 0xFF;
        generated.push(0x5A);
        expected.push(0x5A);
        assert_eq!(generated.len(), 11);
        assert_eq!(generated.to_vec(), expected);
        // A patch at the old end is the appended byte, not the generator's next one.
        assert_ne!(incompressible("p", 11)[10], 0x5A);
    }

    #[test]
    #[should_panic(expected = "past the end")]
    fn set_byte_past_the_end_panics() {
        Generated::incompressible("p", 10).set_byte(10, 0);
    }

    #[test]
    fn stream_difference_finds_offsets_past_the_first_chunk() {
        let generated = Generated::incompressible("s", (2 * CHUNK + 5) as u64);
        let mut bytes = generated.to_vec();
        assert_eq!(
            stream_difference(&mut generated.reader(), &mut bytes.as_slice()).unwrap(),
            None
        );
        bytes[CHUNK + 3] ^= 1;
        assert_eq!(
            stream_difference(&mut generated.reader(), &mut bytes.as_slice()).unwrap(),
            Some(CHUNK as u64 + 3)
        );
        bytes[CHUNK + 3] ^= 1;
        bytes.pop();
        assert_eq!(
            stream_difference(&mut generated.reader(), &mut bytes.as_slice()).unwrap(),
            Some(2 * CHUNK as u64 + 4)
        );
    }

    #[test]
    fn a_generated_entry_equals_a_file_of_its_bytes() {
        let generated = Generated::compressible("e", 5000);
        let mut expected = Model::new();
        expected.generated("a", generated.clone());
        let mut found = Model::new();
        found.file("a", generated.to_vec());
        assert_eq!(expected.first_difference(&found), None);
        let mut edited = generated.to_vec();
        edited[4321] ^= 1;
        found.file("a", edited);
        let shown = expected.first_difference(&found).unwrap();
        assert_eq!(
            shown,
            "\"a\": bytes differ at offset 4321 (expected 5000 bytes, found 5000)"
        );
    }

    #[test]
    fn a_name_visited_twice_is_a_difference() {
        let mut model = Model::new();
        model.dir("d");
        let mut comparison = model.compare();
        comparison.visit("d", Actual::Dir).unwrap();
        comparison.visit("d", Actual::Dir).unwrap();
        assert_eq!(comparison.finish().unwrap(), "\"d\": found more than once");
    }

    #[test]
    fn tree_difference_streams_files_and_names_the_first_difference() {
        let dir = tempfile::tempdir().unwrap();
        let mut model = Model::new();
        model
            .generated("x/big.bin", Generated::incompressible("big", (CHUNK + 10) as u64))
            .file("x/empty", Vec::new())
            .dir("hollow");
        model.add_parent_dirs();
        write_tree(dir.path(), &model).unwrap();
        assert_eq!(tree_difference(dir.path(), &model).unwrap(), None);

        let path = dir.path().join("x/big.bin");
        let mut bytes = fs::read(&path).unwrap();
        bytes[CHUNK + 7] ^= 1;
        fs::write(&path, &bytes).unwrap();
        let shown = tree_difference(dir.path(), &model).unwrap().unwrap();
        assert!(
            shown.contains("\"x/big.bin\"") && shown.contains("offset 1048583"),
            "{shown}"
        );

        fs::write(dir.path().join("x/extra"), b"!").unwrap();
        let shown = tree_difference(dir.path(), &model).unwrap().unwrap();
        assert!(shown.contains("\"x/big.bin\""), "the first in name order: {shown}");
        let mut fixed = model.clone();
        fixed.file("x/big.bin", bytes);
        let shown = tree_difference(dir.path(), &fixed).unwrap().unwrap();
        assert_eq!(shown, "\"x/extra\": unexpected file");

        fs::remove_dir(dir.path().join("hollow")).unwrap();
        fs::remove_file(dir.path().join("x/extra")).unwrap();
        let shown = tree_difference(dir.path(), &fixed).unwrap().unwrap();
        assert_eq!(shown, "\"hollow\": missing (expected dir)");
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
        let err = tree_difference(dir.path(), &Model::new()).unwrap_err();
        assert!(err.to_string().contains("neither a file nor a directory"), "{err}");
    }
}
