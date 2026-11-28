//! The real-data oracle: write a [`Model`] to disk, and compare a directory tree or an archive to
//! it, kind-aware and both ways, naming the first differing entry and byte offset. An archive is
//! read with sevenz-rust2 directly, not through lokr's extract, so lokr's own read path is never
//! its own oracle.

use std::path::Path;

use lokr_core::testdata::{self, Model};
use sevenz_rust2::{ArchiveReader, Password};

/// Create every entry of `model` under `dir`.
pub fn write_to(dir: &Path, model: &Model) {
    testdata::write_tree(dir, model).unwrap_or_else(|e| panic!("write the corpus to {}: {e}", dir.display()));
}

/// The tree under `dir` is exactly `model`.
pub fn assert_tree_eq(dir: &Path, model: &Model) {
    let found = testdata::read_tree(dir).unwrap_or_else(|e| panic!("read the tree {}: {e}", dir.display()));
    if let Some(difference) = model.first_difference(&found) {
        panic!("tree {} differs from the model: {difference}", dir.display());
    }
}

/// The archive at `archive`, opened with `password`, holds exactly `model`.
pub fn assert_archive_eq(archive: &Path, password: &str, model: &Model) {
    let found = read_archive(archive, password);
    if let Some(difference) = model.first_difference(&found) {
        panic!("archive {} differs from the model: {difference}", archive.display());
    }
}

/// Every entry of `archive` as a model: a dir entry as a dir, any other entry as a file with its
/// decoded bytes (an entry without data is an empty file). A name held twice is a failure.
pub fn read_archive(archive: &Path, password: &str) -> Model {
    let mut reader = ArchiveReader::open(archive, Password::from(password))
        .unwrap_or_else(|e| panic!("open {} with sevenz: {e}", archive.display()));
    let mut model = Model::new();
    let mut duplicate = None;
    reader
        .for_each_entries(|entry, data| {
            let name = entry.name().to_string();
            if model.get(&name).is_some() {
                duplicate.get_or_insert(name.clone());
            }
            if entry.is_directory() {
                model.dir(name);
            } else {
                let mut bytes = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
                data.read_to_end(&mut bytes)?;
                model.file(name, bytes);
            }
            Ok(true)
        })
        .unwrap_or_else(|e| panic!("decode {} with sevenz: {e}", archive.display()));
    if let Some(name) = duplicate {
        panic!("archive {} holds {name:?} more than once", archive.display());
    }
    model
}
