//! `lokr add` arguments: quoted globs are expanded here, against the CLI's cwd, and every path is
//! made absolute. An argument that names an existing path is taken literally even if it holds a
//! glob character; one that does not and holds `*`, `?` or `[` is a glob. A glob with no match is
//! an error before anything is sent. Shell-expanded arguments pass through unchanged.
//!
//! Each path goes out with the spelling the user typed, from which the daemon names the entry. A
//! glob match keeps its glob's form: a relative glob gives cwd-relative spellings, an absolute
//! glob gives absolute ones.

use std::io;
use std::path::{Path, PathBuf};

use eyre::{Context, Result, bail, eyre};
use glob::{MatchOptions, Pattern};
use lokr_ipc::AddPath;

const GLOB_CHARS: [char; 3] = ['*', '?', '['];

/// Shell-like: `*` and `?` match neither a `/` nor a leading `.`.
const MATCH: MatchOptions = MatchOptions {
    case_sensitive: true,
    require_literal_separator: true,
    require_literal_leading_dot: true,
};

/// Expand and absolutize `args` against `cwd` (absolute), in argument order; each glob's matches
/// are sorted.
pub fn expand(args: &[String], cwd: &Path) -> Result<Vec<AddPath>> {
    let mut out = Vec::with_capacity(args.len());
    for arg in args {
        let joined = cwd.join(arg);
        let absolute = std::path::absolute(&joined).with_context(|| format!("cannot resolve {arg}"))?;
        let exists = match std::fs::symlink_metadata(&absolute) {
            Ok(_) => true,
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => false,
            Err(e) => return Err(e).with_context(|| format!("cannot stat {arg}")),
        };
        if exists || !arg.contains(GLOB_CHARS) {
            out.push(add_path(arg.clone(), &absolute)?);
            continue;
        }
        let relative = !Path::new(arg).is_absolute();
        let pattern = if relative {
            format!("{}/{arg}", Pattern::escape(utf8(cwd)?))
        } else {
            arg.clone()
        };
        let mut matches = glob::glob_with(&pattern, MATCH)
            .with_context(|| format!("bad glob {arg}"))?
            .collect::<Result<Vec<PathBuf>, glob::GlobError>>()
            .with_context(|| format!("cannot expand {arg}"))?;
        if matches.is_empty() {
            bail!("no match for {arg}");
        }
        matches.sort();
        log::debug!("expand: {arg} -> {} paths", matches.len());
        for found in matches {
            let given = match found.strip_prefix(cwd) {
                Ok(rel) if relative => utf8(rel)?.to_string(),
                _ => utf8(&found)?.to_string(),
            };
            let absolute =
                std::path::absolute(&found).with_context(|| format!("cannot resolve {}", found.display()))?;
            out.push(add_path(given, &absolute)?);
        }
    }
    Ok(out)
}

fn add_path(given: String, absolute: &Path) -> Result<AddPath> {
    Ok(AddPath {
        given,
        // Re-collected from components: a trailing `/` does not travel.
        path: utf8(&absolute.components().collect::<PathBuf>())?.to_string(),
    })
}

/// The wire carries paths as strings; a lossy conversion would name a different file.
fn utf8(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| eyre!("{} is not valid UTF-8", path.display()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::fs;

    use super::*;

    fn cwd() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap();
        (dir, real)
    }

    fn pair(given: &str, path: &Path) -> AddPath {
        AddPath {
            given: given.to_string(),
            path: path.display().to_string(),
        }
    }

    #[test]
    fn globs_expand_against_cwd_and_literals_absolutize() {
        let (dir, cwd) = cwd();
        for name in ["b.pdf", "a.pdf", ".hidden.pdf", "c.txt"] {
            fs::write(cwd.join(name), b"x").unwrap();
        }
        fs::create_dir(cwd.join("sub")).unwrap();
        fs::write(cwd.join("sub").join("d.pdf"), b"x").unwrap();
        let args = vec!["c.txt".to_string(), "*.pdf".to_string(), "./sub/".to_string()];
        let got = expand(&args, &cwd).unwrap();
        assert_eq!(
            got,
            vec![
                pair("c.txt", &cwd.join("c.txt")),
                pair("a.pdf", &cwd.join("a.pdf")),
                pair("b.pdf", &cwd.join("b.pdf")),
                pair("./sub/", &cwd.join("sub")),
            ]
        );
        drop(dir);
    }

    #[test]
    fn absolute_arguments_keep_their_absolute_spelling() {
        let (dir, cwd) = cwd();
        fs::write(cwd.join("a.log"), b"x").unwrap();
        let literal = cwd.join("a.log").display().to_string();
        let glob = format!("{}/*.log", cwd.display());
        // From the same cwd: the spelling stays absolute, so the daemon names it tar-style.
        let got = expand(&[literal.clone(), glob], &cwd).unwrap();
        assert_eq!(
            got,
            vec![pair(&literal, &cwd.join("a.log")), pair(&literal, &cwd.join("a.log"))]
        );
        drop(dir);
    }

    #[test]
    fn glob_with_no_match_is_an_error() {
        let (dir, cwd) = cwd();
        let err = expand(&["*.pdf".to_string()], &cwd).unwrap_err();
        assert_eq!(err.to_string(), "no match for *.pdf");
        drop(dir);
    }

    #[test]
    fn existing_path_with_glob_char_is_literal_and_missing_literal_passes_through() {
        let (dir, cwd) = cwd();
        fs::write(cwd.join("weird[1].txt"), b"x").unwrap();
        fs::write(cwd.join("weird1.txt"), b"x").unwrap();
        let got = expand(&["weird[1].txt".to_string(), "missing.txt".to_string()], &cwd).unwrap();
        assert_eq!(
            got,
            vec![
                pair("weird[1].txt", &cwd.join("weird[1].txt")),
                pair("missing.txt", &cwd.join("missing.txt"))
            ]
        );
        drop(dir);
    }

    #[test]
    fn dotdot_is_kept_for_the_daemon_to_refuse() {
        let (dir, cwd) = cwd();
        let got = expand(&["../lokr-no-such-dir/a.txt".to_string()], &cwd).unwrap();
        assert_eq!(got[0].given, "../lokr-no-such-dir/a.txt");
        assert!(got[0].path.contains("/../"), "{got:?}");
        drop(dir);
    }
}
