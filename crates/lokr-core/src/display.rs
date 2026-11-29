//! How a path reads on a human line: a path under the home directory starts with `~`. Every
//! archive path the CLI prints, and every path in a message the daemon builds, goes through
//! [`shown`]. JSON fields and `checkout`'s stdout dir stay canonical, for scripts.

use std::path::Path;

/// `path` with a leading home directory written as `~`: `~` for the home dir itself, `~/rest`
/// under it. Any other path prints as is. The home dir is the one `~` expands to in the config
/// (`dirs::home_dir`), tried as given and then canonical, since archive paths are canonical.
pub fn shown(path: impl AsRef<Path>) -> String {
    let path = path.as_ref();
    let Some(home) = dirs::home_dir() else {
        return path.display().to_string();
    };
    if let Some(text) = shown_under(path, &home) {
        return text;
    }
    match home.canonicalize() {
        Ok(canonical) if canonical != home => {
            shown_under(path, &canonical).unwrap_or_else(|| path.display().to_string())
        }
        _ => path.display().to_string(),
    }
}

/// `path` relative to `home` as `~` or `~/rest`, or `None` when `path` is not under `home`. The
/// match is per path component, so `/home/u2` is not under `/home/u`. A relative or root `home`
/// matches nothing: collapsing `/` would put a `~` on every path.
pub fn shown_under(path: &Path, home: &Path) -> Option<String> {
    if !home.is_absolute() || home.parent().is_none() {
        return None;
    }
    let rest = path.strip_prefix(home).ok()?;
    if rest.as_os_str().is_empty() {
        Some("~".to_string())
    } else {
        Some(format!("~/{}", rest.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_under_home_starts_with_a_tilde() {
        let home = Path::new("/home/u");
        assert_eq!(
            shown_under(Path::new("/home/u/box.7z"), home).as_deref(),
            Some("~/box.7z")
        );
        assert_eq!(
            shown_under(Path::new("/home/u/docs/tax/2025.7z"), home).as_deref(),
            Some("~/docs/tax/2025.7z")
        );
        assert_eq!(shown_under(Path::new("/home/u"), home).as_deref(), Some("~"));
        assert_eq!(
            shown_under(Path::new("/home/u/box.7z"), Path::new("/home/u/")).as_deref(),
            Some("~/box.7z")
        );
    }

    #[test]
    fn a_sibling_that_only_starts_with_the_home_string_is_unchanged() {
        let home = Path::new("/home/u");
        assert_eq!(shown_under(Path::new("/home/u2/box.7z"), home), None);
        assert_eq!(shown_under(Path::new("/home/user/box.7z"), home), None);
        assert_eq!(shown_under(Path::new("/srv/box.7z"), home), None);
        assert_eq!(shown_under(Path::new("/home"), home), None);
    }

    #[test]
    fn a_root_or_relative_home_collapses_nothing() {
        assert_eq!(shown_under(Path::new("/box.7z"), Path::new("/")), None);
        assert_eq!(shown_under(Path::new("u/box.7z"), Path::new("u")), None);
    }

    #[test]
    fn shown_uses_the_home_dir_and_leaves_other_paths_canonical() {
        let home = dirs::home_dir().expect("a home dir");
        assert_eq!(shown(home.join("box.7z")), "~/box.7z");
        assert_eq!(shown(&home), "~");
        let sibling = format!("{}2/box.7z", home.display());
        assert_eq!(shown(&sibling), sibling);
        assert_eq!(shown("/nowhere/box.7z"), "/nowhere/box.7z");
    }
}
