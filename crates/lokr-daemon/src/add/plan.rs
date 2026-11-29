//! Turn the absolute paths of an `Add` request into archive entries, rejecting loudly before
//! anything is written: a symlink, a `..` segment, the archive itself, a lokr temp, lock or delete
//! staging file, anything under lokr's runtime dir, and anything that is not a regular file or a
//! directory. Directories recurse; each file found is checked the same way.
//!
//! An entry name is the path as the user gave it (`AddPath::given`), normalized like tar: leading
//! `/` stripped, `.` segments removed. `/home/x/a.pdf` is stored as `home/x/a.pdf` wherever the
//! cwd is; `a.pdf` is stored as `a.pdf`. A file under a directory argument is named by the
//! directory's name plus its path under it. The given spelling must resolve, against the cwd, to
//! the absolute path the daemon opens.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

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
    #[error("{0} has a `..` segment")]
    DotDot(PathBuf),
    #[error("{0} is a symlink; lokr adds only regular files and directories")]
    Symlink(PathBuf),
    #[error("{0} is not a regular file or a directory")]
    NotRegular(PathBuf),
    #[error("{0} is the archive itself")]
    ArchiveItself(PathBuf),
    #[error("{0} is a lokr temp, lock or delete staging file")]
    LokrInternal(PathBuf),
    #[error("{path} is under lokr's runtime dir {runtime_dir}")]
    UnderRuntimeDir { path: PathBuf, runtime_dir: PathBuf },
    #[error("{0} is not valid UTF-8")]
    NotUtf8(PathBuf),
    #[error("{given:?} does not resolve to {path} from {cwd}")]
    GivenMismatch { given: String, path: PathBuf, cwd: PathBuf },
    #[error("{path} is given twice, as {first:?} and as {second:?}")]
    TwoNames {
        path: PathBuf,
        first: String,
        second: String,
    },
    #[error("{first} and {second} would both be stored as {name:?}")]
    NameClash {
        name: String,
        first: PathBuf,
        second: PathBuf,
    },
    #[error("cannot name an entry for {path}")]
    BadName {
        path: PathBuf,
        #[source]
        source: EntryNameError,
    },
    #[error("cannot add {path}")]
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

/// Every entry of one `Add`, in argument order, each directory before its contents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddPlan {
    pub entries: Vec<PlannedEntry>,
    /// The client's cwd: never removed, even when it ends up empty.
    pub cwd: PathBuf,
}

/// Plan an add into the archive `archive` (an archive identity). `runtime_dir` is lokr's runtime
/// dir, canonicalized.
pub fn plan(archive: &Path, paths: &[AddPath], cwd: &str, runtime_dir: &Path) -> Result<AddPlan, Rejection> {
    log::debug!("plan: {} paths into {}", paths.len(), archive.display());
    let cwd = absolute(cwd)?;
    let mut planner = Planner {
        archive,
        runtime_dir,
        entries: Vec::new(),
        by_name: BTreeMap::new(),
        by_path: BTreeMap::new(),
    };
    for arg in paths {
        let path = absolute(&arg.path)?;
        if path.components().any(|c| c == Component::ParentDir) {
            return Err(Rejection::DotDot(path));
        }
        let resolves_to = std::path::absolute(cwd.join(&arg.given)).map_err(|source| Rejection::Io {
            path: path.clone(),
            source,
        })?;
        if resolves_to != path {
            return Err(Rejection::GivenMismatch {
                given: arg.given.clone(),
                path,
                cwd: cwd.clone(),
            });
        }
        let name = given_name(&arg.given, &path)?;
        planner.visit(&path, name)?;
    }
    log::debug!("plan: {} entries", planner.entries.len());
    Ok(AddPlan {
        entries: planner.entries,
        cwd,
    })
}

/// The entry name of an argument as given; `None` when it normalizes to nothing (`.`, `/`), so
/// its contents are named without a prefix.
fn given_name(given: &str, path: &Path) -> Result<Option<String>, Rejection> {
    match normalize_entry_name(given) {
        Ok(name) => Ok(Some(name)),
        Err(EntryNameError::Empty(_)) => Ok(None),
        Err(EntryNameError::DotDot(_)) => Err(Rejection::DotDot(path.to_path_buf())),
        Err(source) => Err(Rejection::BadName {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn absolute(path: &str) -> Result<PathBuf, Rejection> {
    let path = PathBuf::from(path);
    if !path.is_absolute() {
        return Err(Rejection::NotAbsolute(path.display().to_string()));
    }
    Ok(path)
}

/// `<parent name>/<file name>`, or the bare file name under an unnamed parent.
fn child_name(parent: Option<&str>, child: &Path) -> Result<String, Rejection> {
    let file_name = child
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| Rejection::NotUtf8(child.to_path_buf()))?;
    let joined = match parent {
        Some(parent) => format!("{parent}/{file_name}"),
        None => file_name.to_string(),
    };
    normalize_entry_name(&joined).map_err(|source| Rejection::BadName {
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
    fn visit(&mut self, path: &Path, name: Option<String>) -> Result<(), Rejection> {
        if path.components().any(|c| c == Component::ParentDir) {
            return Err(Rejection::DotDot(path.to_path_buf()));
        }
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
            let name = name.ok_or_else(|| Rejection::NotRegular(path.to_path_buf()))?;
            self.push(PlannedEntry::File {
                path: path.to_path_buf(),
                name,
            })
        } else if file_type.is_dir() {
            // `.` or `/` given has no entry name: its contents are named relative to it.
            if let Some(name) = &name {
                self.push(PlannedEntry::Dir {
                    path: path.to_path_buf(),
                    name: name.clone(),
                })?;
            }
            let mut children = fs::read_dir(path)
                .map_err(io_error)?
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<io::Result<Vec<_>>>()
                .map_err(io_error)?;
            children.sort();
            for child in children {
                let child_name = child_name(name.as_deref(), &child)?;
                self.visit(&child, Some(child_name))?;
            }
            Ok(())
        } else {
            Err(Rejection::NotRegular(path.to_path_buf()))
        }
    }

    /// Add an entry. The same path under the same name (a file and its directory both given) is
    /// one entry; one path under two names, or two paths under one name, is an error.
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

        /// Each argument as the CLI sends it: the typed spelling plus its absolute path.
        fn arg(&self, given: &str) -> AddPath {
            AddPath {
                given: given.to_string(),
                path: std::path::absolute(self.work().join(given))
                    .unwrap()
                    .display()
                    .to_string(),
            }
        }

        fn plan(&self, given: &[&str]) -> Result<AddPlan, Rejection> {
            let paths: Vec<AddPath> = given.iter().map(|g| self.arg(g)).collect();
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
    fn names_follow_the_given_spelling_and_directories_recurse() {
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

    #[test]
    fn absolute_argument_is_stored_tar_style_even_under_the_cwd() {
        let fx = Fixture::new();
        let a = fx.write("sub/a.pdf", b"a");
        let plan = fx.plan(&[&text(&a), "sub/a.pdf"]).unwrap_err();
        // Two spellings of one file give two names for one path: a clash, never a silent pick.
        assert!(matches!(plan, Rejection::TwoNames { .. }), "{plan}");

        let plan = fx.plan(&[&text(&a)]).unwrap();
        assert_eq!(names(&plan), vec![text(&a).trim_start_matches('/')]);
        let plan = fx.plan(&[&text(&fx.work().join("sub"))]).unwrap();
        let dir = text(&fx.work().join("sub"));
        let dir = dir.trim_start_matches('/');
        assert_eq!(names(&plan), vec![dir.to_string(), format!("{dir}/a.pdf")]);
    }

    #[test]
    fn dot_has_no_entry_but_its_files_do() {
        let fx = Fixture::new();
        fx.write("a.txt", b"a");
        let plan = fx.plan(&["."]).unwrap();
        assert_eq!(names(&plan), vec!["a.txt"]);
    }

    #[test]
    fn given_spelling_must_resolve_to_the_path() {
        let fx = Fixture::new();
        let a = fx.write("a.txt", b"a");
        fx.write("b.txt", b"b");
        let paths = vec![AddPath {
            given: "b.txt".to_string(),
            path: text(&a),
        }];
        let err = plan(&fx.archive(), &paths, &text(&fx.work()), &fx.runtime()).unwrap_err();
        assert!(matches!(err, Rejection::GivenMismatch { .. }), "{err}");
    }

    #[test]
    fn rejects_dotdot_symlink_and_relative_paths() {
        let fx = Fixture::new();
        let a = fx.write("a.txt", b"a");
        assert!(matches!(fx.plan(&["../work/a.txt"]), Err(Rejection::DotDot(_))));

        symlink(&a, fx.work().join("link.txt")).unwrap();
        assert!(matches!(fx.plan(&["link.txt"]), Err(Rejection::Symlink(_))));

        let relative = vec![AddPath {
            given: "a.txt".into(),
            path: "a.txt".into(),
        }];
        let err = plan(&fx.archive(), &relative, "/", &fx.runtime()).unwrap_err();
        assert!(matches!(err, Rejection::NotAbsolute(_)), "{err}");
        let err = plan(&fx.archive(), &[fx.arg("a.txt")], "work", &fx.runtime()).unwrap_err();
        assert!(matches!(err, Rejection::NotAbsolute(_)), "{err}");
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
    fn rejects_fifo_missing_path_and_name_clash() {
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

        // `/<root>/f.txt` given absolute is stored as `<root>/f.txt`; the relative
        // `<root>/f.txt` under the cwd gets the same name from a different file.
        let outside = fx.root().join("f.txt");
        fs::write(&outside, b"2").unwrap();
        let root = text(&fx.root());
        let relative = format!("{}/f.txt", root.trim_start_matches('/'));
        fx.write(&relative, b"1");
        let err = fx.plan(&[&relative, &text(&outside)]).unwrap_err();
        assert!(matches!(&err, Rejection::NameClash { .. }), "{err}");

        // The same path twice is one entry.
        let plan = fx.plan(&[&relative, &relative]).unwrap();
        assert_eq!(plan.entries.len(), 1);
    }
}
