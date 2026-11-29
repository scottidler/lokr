//! Turn the absolute paths of an `Add` request into archive entries, rejecting loudly before
//! anything is written: a symlink, the archive itself, a lokr temp file, a legacy `.lokr-lock` sidecar or a delete staging file,
//! anything under lokr's runtime dir, and anything that is not a regular file or a directory.
//! Directories recurse; each file found is checked the same way.
//!
//! An entry name comes from the canonical path, never from how the path was typed: a file is
//! stored as its file name (`~/Downloads/IMG_0006.jpg` -> `IMG_0006.jpg`), a directory as its own
//! name plus the path under it (`~/Pictures/trip` -> `trip/...`). `.`, `docs/` and `../notes.txt`
//! are named from what they resolve to, so `..` needs no refusing; `/` has no name and is refused.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use lokr_core::display::shown;
use lokr_core::entry::{EntryNameError, normalize_entry_name};
use lokr_core::identity::archive_identity;
use lokr_core::names::is_lokr_internal;
use lokr_ipc::AddPath;
use thiserror::Error;

/// Why an `Add` request is refused before anything is written.
#[derive(Debug, Error)]
pub enum Rejection {
    #[error("{0} is not an absolute path")]
    NotAbsolute(String),
    #[error(
        "{} has no name to store it under; add a file or directory inside it instead",
        shown(.0)
    )]
    NoName(PathBuf),
    #[error(
        "{} is a symlink; lokr adds only regular files and directories",
        shown(.0)
    )]
    Symlink(PathBuf),
    #[error(
        "{} is not a regular file or a directory",
        shown(.0)
    )]
    NotRegular(PathBuf),
    #[error(
        "{} is the archive itself",
        shown(.0)
    )]
    ArchiveItself(PathBuf),
    #[error(
        "{} is a lokr temp file, a legacy .lokr-lock sidecar or a delete staging file; lokr owns it, so it is not added",
        shown(.0)
    )]
    LokrInternal(PathBuf),
    #[error(
        "{} is under lokr's runtime dir {}",
        shown(.path),
        shown(.runtime_dir)
    )]
    UnderRuntimeDir { path: PathBuf, runtime_dir: PathBuf },
    #[error(
        "{} is not valid UTF-8",
        shown(.0)
    )]
    NotUtf8(PathBuf),
    #[error(
        "{} changed while it was being resolved; make sure nothing is moving or replacing it, then run the add again",
        shown(.0)
    )]
    Moved(PathBuf),
    #[error(
        "{} is given twice, as {first:?} and as {second:?}",
        shown(.path)
    )]
    TwoNames {
        path: PathBuf,
        first: String,
        second: String,
    },
    #[error(
        "{} and {} would both be stored as {name:?}",
        shown(.first),
        shown(.second)
    )]
    NameClash {
        name: String,
        first: PathBuf,
        second: PathBuf,
    },
    #[error(
        "cannot name an entry for {}",
        shown(.path)
    )]
    BadName {
        path: PathBuf,
        #[source]
        source: EntryNameError,
    },
    #[error(
        "cannot add {}",
        shown(.path)
    )]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// One source and the entry it becomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedEntry {
    File {
        path: PathBuf,
        name: String,
    },
    /// A directory argument or a directory under one. Its entry keeps an empty directory in the
    /// archive, so removing it from disk once it is empty loses nothing.
    Dir {
        path: PathBuf,
        name: String,
    },
}

impl PlannedEntry {
    pub fn name(&self) -> &str {
        match self {
            Self::File { name, .. } | Self::Dir { name, .. } => name,
        }
    }

    pub fn path(&self) -> &Path {
        match self {
            Self::File { path, .. } | Self::Dir { path, .. } => path,
        }
    }
}

/// Every entry of one `Add`, in argument order, each directory before its contents. Every path is
/// canonical.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddPlan {
    pub entries: Vec<PlannedEntry>,
    /// The client's cwd, canonical when it resolves: never removed, even when it ends up empty.
    pub cwd: PathBuf,
}

/// Plan an add into the archive `archive` (an archive identity). `runtime_dir` is lokr's runtime
/// dir, canonicalized.
pub fn plan(archive: &Path, paths: &[AddPath], cwd: &str, runtime_dir: &Path) -> Result<AddPlan, Rejection> {
    log::debug!("plan: {} paths into {}", paths.len(), archive.display());
    let cwd = absolute(cwd)?;
    // A cwd that no longer resolves matches no planned directory, so nothing is protected wrongly.
    let cwd = fs::canonicalize(&cwd).unwrap_or(cwd);
    let mut planner = Planner {
        archive,
        runtime_dir,
        entries: Vec::new(),
        by_name: BTreeMap::new(),
        by_path: BTreeMap::new(),
    };
    for arg in paths {
        let path = absolute(&arg.path)?;
        let canonical = canonical_source(&path)?;
        let name = base_name(&canonical, &path)?;
        planner.visit(&canonical, name)?;
    }
    log::debug!("plan: {} entries", planner.entries.len());
    Ok(AddPlan {
        entries: planner.entries,
        cwd,
    })
}

fn absolute(path: &str) -> Result<PathBuf, Rejection> {
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(Rejection::NotAbsolute(path.display().to_string()));
    }
    Ok(path)
}

/// The canonical path of an argument. The argument itself must not be a symlink (what it points
/// at would be added under the target's name), and the canonical path must be the same inode the
/// argument named when it was checked.
fn canonical_source(path: &Path) -> Result<PathBuf, Rejection> {
    let io_error = |source| Rejection::Io {
        path: path.to_path_buf(),
        source,
    };
    let given = fs::symlink_metadata(path).map_err(io_error)?;
    if given.file_type().is_symlink() {
        return Err(Rejection::Symlink(path.to_path_buf()));
    }
    let canonical = fs::canonicalize(path).map_err(io_error)?;
    let resolved = fs::symlink_metadata(&canonical).map_err(io_error)?;
    if (resolved.dev(), resolved.ino()) != (given.dev(), given.ino()) {
        return Err(Rejection::Moved(path.to_path_buf()));
    }
    log::trace!("canonical_source: {} -> {}", path.display(), canonical.display());
    Ok(canonical)
}

/// The entry name of an argument: the last segment of its canonical path. `/` has none.
fn base_name(canonical: &Path, given: &Path) -> Result<String, Rejection> {
    let name = canonical
        .file_name()
        .ok_or_else(|| Rejection::NoName(given.to_path_buf()))?
        .to_str()
        .ok_or_else(|| Rejection::NotUtf8(canonical.to_path_buf()))?;
    normalize_entry_name(name).map_err(|source| Rejection::BadName {
        path: canonical.to_path_buf(),
        source,
    })
}

/// `<parent name>/<file name>`.
fn child_name(parent: &str, child: &Path) -> Result<String, Rejection> {
    let file_name = child
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| Rejection::NotUtf8(child.to_path_buf()))?;
    normalize_entry_name(&format!("{parent}/{file_name}")).map_err(|source| Rejection::BadName {
        path: child.to_path_buf(),
        source,
    })
}

struct Planner<'a> {
    archive: &'a Path,
    runtime_dir: &'a Path,
    entries: Vec<PlannedEntry>,
    by_name: BTreeMap<String, PathBuf>,
    by_path: BTreeMap<PathBuf, String>,
}

impl Planner<'_> {
    /// Check `path` and add it as `name`; a directory recurses, naming each child `name/<child>`.
    fn visit(&mut self, path: &Path, name: String) -> Result<(), Rejection> {
        let io_error = |source| Rejection::Io {
            path: path.to_path_buf(),
            source,
        };
        let metadata = fs::symlink_metadata(path).map_err(io_error)?;
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            return Err(Rejection::Symlink(path.to_path_buf()));
        }
        if is_lokr_internal(path) {
            return Err(Rejection::LokrInternal(path.to_path_buf()));
        }
        let identity = archive_identity(path).map_err(io_error)?;
        if identity == self.archive {
            return Err(Rejection::ArchiveItself(path.to_path_buf()));
        }
        if identity.starts_with(self.runtime_dir) {
            return Err(Rejection::UnderRuntimeDir {
                path: path.to_path_buf(),
                runtime_dir: self.runtime_dir.to_path_buf(),
            });
        }
        if file_type.is_file() {
            self.push(PlannedEntry::File {
                path: path.to_path_buf(),
                name,
            })
        } else if file_type.is_dir() {
            self.push(PlannedEntry::Dir {
                path: path.to_path_buf(),
                name: name.clone(),
            })?;
            let mut children = fs::read_dir(path)
                .map_err(io_error)?
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<io::Result<Vec<_>>>()
                .map_err(io_error)?;
            children.sort();
            for child in children {
                let child_name = child_name(&name, &child)?;
                self.visit(&child, child_name)?;
            }
            Ok(())
        } else {
            Err(Rejection::NotRegular(path.to_path_buf()))
        }
    }

    /// Add an entry. The same path under the same name (one directory given twice) is one entry;
    /// one path under two names (a file given alone and through its directory), or two paths
    /// under one name, is an error.
    fn push(&mut self, entry: PlannedEntry) -> Result<(), Rejection> {
        if let Some(first) = self.by_path.get(entry.path())
            && first != entry.name()
        {
            return Err(Rejection::TwoNames {
                path: entry.path().to_path_buf(),
                first: first.clone(),
                second: entry.name().to_string(),
            });
        }
        match self.by_name.get(entry.name()) {
            Some(first) if first == entry.path() => Ok(()),
            Some(first) => Err(Rejection::NameClash {
                name: entry.name().to_string(),
                first: first.clone(),
                second: entry.path().to_path_buf(),
            }),
            None => {
                self.by_name
                    .insert(entry.name().to_string(), entry.path().to_path_buf());
                self.by_path
                    .insert(entry.path().to_path_buf(), entry.name().to_string());
                self.entries.push(entry);
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::os::unix::fs::symlink;

    use super::*;

    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let fx = Self {
                dir: tempfile::tempdir().unwrap(),
            };
            fs::create_dir_all(fx.work()).unwrap();
            fs::create_dir_all(fx.runtime()).unwrap();
            fx
        }

        fn root(&self) -> PathBuf {
            self.dir.path().canonicalize().unwrap()
        }

        fn work(&self) -> PathBuf {
            self.root().join("work")
        }

        fn runtime(&self) -> PathBuf {
            self.root().join("run").join("lokr")
        }

        fn archive(&self) -> PathBuf {
            self.work().join("box.7z")
        }

        fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
            let path = self.work().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        }

        /// Each argument as the CLI sends it: absolute against `work/`, `..` and all.
        fn arg(&self, typed: &str) -> AddPath {
            AddPath {
                path: std::path::absolute(self.work().join(typed))
                    .unwrap()
                    .display()
                    .to_string(),
            }
        }

        fn plan(&self, typed: &[&str]) -> Result<AddPlan, Rejection> {
            let paths: Vec<AddPath> = typed.iter().map(|t| self.arg(t)).collect();
            plan(
                &self.archive(),
                &paths,
                &self.work().display().to_string(),
                &self.runtime(),
            )
        }
    }

    fn names(plan: &AddPlan) -> Vec<&str> {
        plan.entries.iter().map(PlannedEntry::name).collect()
    }

    fn text(path: &Path) -> String {
        path.display().to_string()
    }

    #[test]
    fn a_file_is_named_by_its_file_name_and_a_directory_keeps_its_own_name() {
        let fx = Fixture::new();
        fx.write("a.txt", b"a");
        fx.write("docs/b.txt", b"b");
        fx.write("docs/sub/c.txt", b"c");
        fs::create_dir_all(fx.work().join("docs/empty")).unwrap();
        let plan = fx.plan(&["a.txt", "./docs/", "a.txt"]).unwrap();
        assert_eq!(
            names(&plan),
            vec![
                "a.txt",
                "docs",
                "docs/b.txt",
                "docs/empty",
                "docs/sub",
                "docs/sub/c.txt"
            ]
        );
        assert!(matches!(&plan.entries[1], PlannedEntry::Dir { name, .. } if name == "docs"));
        assert_eq!(plan.cwd, fx.work());
    }

    /// G1: the typed spelling never reaches the name. A nested or absolute file is its file name;
    /// an absolute directory is its own name.
    #[test]
    fn nested_and_absolute_arguments_are_named_from_the_canonical_path() {
        let fx = Fixture::new();
        let a = fx.write("sub/deeper/a.pdf", b"a");
        assert_eq!(names(&fx.plan(&[&text(&a)]).unwrap()), vec!["a.pdf"]);
        assert_eq!(names(&fx.plan(&["sub/deeper/a.pdf"]).unwrap()), vec!["a.pdf"]);
        let plan = fx.plan(&[&text(&fx.work().join("sub"))]).unwrap();
        assert_eq!(names(&plan), vec!["sub", "sub/deeper", "sub/deeper/a.pdf"]);
        // Two spellings of one file are one entry: the name no longer depends on the spelling.
        let plan = fx.plan(&[&text(&a), "sub/deeper/a.pdf"]).unwrap();
        assert_eq!(names(&plan), vec!["a.pdf"]);
    }

    #[test]
    fn dot_takes_the_directory_s_own_name() {
        let fx = Fixture::new();
        fx.write("a.txt", b"a");
        let plan = fx.plan(&["."]).unwrap();
        assert_eq!(names(&plan), vec!["work", "work/a.txt"]);
        assert_eq!(plan.entries[0].path(), plan.cwd, "the cwd is planned, and protected");
    }

    #[test]
    fn dotdot_resolves_and_is_named_by_where_it_lands() {
        let fx = Fixture::new();
        let notes = fx.root().join("notes.txt");
        fs::write(&notes, b"n").unwrap();
        let plan = fx.plan(&["../notes.txt"]).unwrap();
        assert_eq!(names(&plan), vec!["notes.txt"]);
        assert_eq!(plan.entries[0].path(), notes);
        fx.write("x/a.txt", b"a");
        assert_eq!(names(&fx.plan(&["x/../x/a.txt"]).unwrap()), vec!["a.txt"]);
    }

    #[test]
    fn root_has_no_name_and_is_refused() {
        let fx = Fixture::new();
        let err = plan(
            &fx.archive(),
            &[AddPath { path: "/".to_string() }],
            &text(&fx.work()),
            &fx.runtime(),
        )
        .unwrap_err();
        assert!(matches!(err, Rejection::NoName(_)), "{err}");
    }

    #[test]
    fn a_file_given_directly_and_through_its_directory_has_two_names() {
        let fx = Fixture::new();
        fx.write("docs/a.txt", b"a");
        let err = fx.plan(&["docs/a.txt", "docs"]).unwrap_err();
        assert!(
            matches!(&err, Rejection::TwoNames { first, second, .. } if first == "a.txt" && second == "docs/a.txt"),
            "{err}"
        );
    }

    #[test]
    fn same_file_name_from_two_dirs_is_a_name_clash() {
        let fx = Fixture::new();
        fx.write("a/notes.txt", b"1");
        fx.write("b/notes.txt", b"2");
        let err = fx.plan(&["a/notes.txt", "b/notes.txt"]).unwrap_err();
        assert!(
            matches!(&err, Rejection::NameClash { name, .. } if name == "notes.txt"),
            "{err}"
        );
    }

    #[test]
    fn rejects_symlink_and_relative_paths() {
        let fx = Fixture::new();
        let a = fx.write("a.txt", b"a");
        symlink(&a, fx.work().join("link.txt")).unwrap();
        assert!(matches!(fx.plan(&["link.txt"]), Err(Rejection::Symlink(_))));
        // A trailing slash does not travel, so a symlink to a directory is refused too.
        fs::create_dir_all(fx.work().join("real")).unwrap();
        symlink(fx.work().join("real"), fx.work().join("dirlink")).unwrap();
        assert!(matches!(fx.plan(&["dirlink"]), Err(Rejection::Symlink(_))));

        let relative = vec![AddPath { path: "a.txt".into() }];
        let err = plan(&fx.archive(), &relative, "/", &fx.runtime()).unwrap_err();
        assert!(matches!(err, Rejection::NotAbsolute(_)), "{err}");
        let err = plan(&fx.archive(), &[fx.arg("a.txt")], "work", &fx.runtime()).unwrap_err();
        assert!(matches!(err, Rejection::NotAbsolute(_)), "{err}");
    }

    #[test]
    fn a_path_through_a_symlinked_dir_is_stored_from_its_canonical_path() {
        let fx = Fixture::new();
        let a = fx.write("real/a.txt", b"a");
        symlink(fx.work().join("real"), fx.work().join("dirlink")).unwrap();
        let plan = fx.plan(&["dirlink/a.txt"]).unwrap();
        assert_eq!(names(&plan), vec!["a.txt"]);
        assert_eq!(plan.entries[0].path(), a, "the source deleted is the real file");
    }

    #[test]
    fn rejects_symlink_found_inside_a_directory() {
        let fx = Fixture::new();
        let a = fx.write("docs/a.txt", b"a");
        symlink(&a, fx.work().join("docs/link.txt")).unwrap();
        let err = fx.plan(&["docs"]).unwrap_err();
        assert!(
            matches!(&err, Rejection::Symlink(p) if p.ends_with("docs/link.txt")),
            "{err}"
        );
    }

    #[test]
    fn rejects_archive_internal_files_and_runtime_dir() {
        let fx = Fixture::new();
        fs::write(fx.archive(), b"not really 7z").unwrap();
        assert!(matches!(fx.plan(&["box.7z"]), Err(Rejection::ArchiveItself(_))));
        // The archive inside a directory argument is refused just the same.
        assert!(matches!(fx.plan(&["."]), Err(Rejection::ArchiveItself(_))));

        // A legacy lock sidecar, from before locks moved to the runtime dir.
        fx.write("box.7z.lokr-lock", b"");
        assert!(matches!(
            fx.plan(&["box.7z.lokr-lock"]),
            Err(Rejection::LokrInternal(_))
        ));
        fx.write(".a.txt.lokr-del-77", b"x");
        assert!(matches!(
            fx.plan(&[".a.txt.lokr-del-77"]),
            Err(Rejection::LokrInternal(_))
        ));

        let stray = fx.runtime().join("checkouts").join("f.txt");
        fs::create_dir_all(stray.parent().unwrap()).unwrap();
        fs::write(&stray, b"plaintext").unwrap();
        assert!(matches!(
            fx.plan(&[&text(&stray)]),
            Err(Rejection::UnderRuntimeDir { .. })
        ));
        // Reached through a directory argument above it, too.
        assert!(matches!(
            fx.plan(&[&text(&fx.root().join("run"))]),
            Err(Rejection::UnderRuntimeDir { .. })
        ));
    }

    #[test]
    fn rejects_fifo_and_missing_path() {
        let fx = Fixture::new();
        let fifo = fx.work().join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert!(matches!(fx.plan(&["pipe"]), Err(Rejection::NotRegular(_))));
        assert!(matches!(fx.plan(&["nope"]), Err(Rejection::Io { .. })));
        // The same path twice is one entry.
        fx.write("f.txt", b"1");
        let plan = fx.plan(&["f.txt", "f.txt"]).unwrap();
        assert_eq!(plan.entries.len(), 1);
    }
}
