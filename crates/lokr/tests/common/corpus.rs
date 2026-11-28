//! The real-data oracle: write a [`Model`] to disk, and compare a directory tree or an archive to
//! it, kind-aware and both ways, naming the first differing entry and byte offset. Both
//! comparisons stream every file in 1 MiB chunks against the model, so a 1 GiB stress file is
//! never held whole. An archive is read with sevenz-rust2 directly, not through lokr's extract,
//! so lokr's own read path is never its own oracle.

use std::io;
use std::path::Path;

use lokr_core::testdata::{self, Actual, Model};
use sevenz_rust2::{ArchiveReader, Password};

/// Create every entry of `model` under `dir`.
pub fn write_to(dir: &Path, model: &Model) {
    testdata::write_tree(dir, model).unwrap_or_else(|e| panic!("write the corpus to {}: {e}", dir.display()));
}

/// The tree under `dir` is exactly `model`.
pub fn assert_tree_eq(dir: &Path, model: &Model) {
    let difference =
        testdata::tree_difference(dir, model).unwrap_or_else(|e| panic!("read the tree {}: {e}", dir.display()));
    if let Some(difference) = difference {
        panic!("tree {} differs from the model: {difference}", dir.display());
    }
}

/// The archive at `archive`, opened with `password`, holds exactly `model`: a dir entry as a dir,
/// any other entry as a file with its decoded bytes (an entry without data is an empty file). A
/// name held twice is a difference.
pub fn assert_archive_eq(archive: &Path, password: &str, model: &Model) {
    let mut reader = ArchiveReader::open(archive, Password::from(password))
        .unwrap_or_else(|e| panic!("open {} with sevenz: {e}", archive.display()));
    let mut comparison = model.compare();
    reader
        .for_each_entries(|entry, data| {
            let name = entry.name().to_string();
            if entry.is_directory() {
                comparison.visit(&name, Actual::Dir)?;
            } else {
                comparison.visit(
                    &name,
                    Actual::File {
                        len: entry.size(),
                        data,
                    },
                )?;
                // A comparison stops at the first differing chunk; the rest of the entry is
                // decoded here so the next entry starts where the block expects.
                io::copy(data, &mut io::sink())?;
            }
            Ok(true)
        })
        .unwrap_or_else(|e| panic!("decode {} with sevenz: {e}", archive.display()));
    if let Some(difference) = comparison.finish() {
        panic!("archive {} differs from the model: {difference}", archive.display());
    }
}
