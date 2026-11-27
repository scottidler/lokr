//! Archive identity: the key the KeyStore, the locks and the manifests share. It is the archive's
//! absolute path with the parent directory canonicalized; the archive file itself may not exist
//! yet, so it is not canonicalized.

use std::io;
use std::path::{Path, PathBuf};

/// The identity of the archive at `path`. Fails when the parent directory does not exist.
pub fn archive_identity(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let file_name = absolute.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("archive path {} has no file name", path.display()),
        )
    })?;
    let parent = absolute.parent().unwrap_or(Path::new("/"));
    let parent = parent.canonicalize().map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("archive directory {} cannot be resolved: {e}", parent.display()),
        )
    })?;
    Ok(parent.join(file_name))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn identity_canonicalizes_parent_but_not_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap();
        std::fs::create_dir(real.join("sub")).unwrap();
        let spelled = real.join("sub").join("..").join("sub").join("x.7z");
        assert_eq!(archive_identity(&spelled).unwrap(), real.join("sub").join("x.7z"));
    }

    #[test]
    fn identity_fails_for_missing_parent() {
        let dir = tempfile::tempdir().unwrap();
        let err = archive_identity(&dir.path().join("nope").join("x.7z")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }
}
