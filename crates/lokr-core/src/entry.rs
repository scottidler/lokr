//! Archive entry names: `/`-separated relative paths. Normalizing strips a leading `/` and removes
//! `.` and empty segments; a `..` segment is a loud error before anything is written. `add`
//! derives names from canonical paths (a file's name, a directory's name and the paths under it);
//! `rm` normalizes its operands with the same rule.

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EntryNameError {
    #[error("entry name {0:?} contains a `..` segment")]
    DotDot(String),
    #[error("entry name {0:?} is empty after normalization")]
    Empty(String),
    #[error("entry name {0:?} contains a NUL or backslash")]
    BadCharacter(String),
    #[error("entry name {given:?} is not normalized; expected {normalized:?}")]
    NotNormalized { given: String, normalized: String },
}

/// Normalize a path-like string into an entry name: `/home/x/./a.pdf` -> `home/x/a.pdf`.
pub fn normalize_entry_name(given: &str) -> Result<String, EntryNameError> {
    if given.contains('\0') || given.contains('\\') {
        return Err(EntryNameError::BadCharacter(given.to_string()));
    }
    let mut segments = Vec::new();
    for segment in given.split('/') {
        match segment {
            "" | "." => {}
            ".." => return Err(EntryNameError::DotDot(given.to_string())),
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        return Err(EntryNameError::Empty(given.to_string()));
    }
    Ok(segments.join("/"))
}

/// Accept only a name that is already normalized: what the engine writes is exactly what it was
/// given, never a silently corrected name.
pub fn validate_entry_name(name: &str) -> Result<(), EntryNameError> {
    let normalized = normalize_entry_name(name)?;
    if normalized != name {
        return Err(EntryNameError::NotNormalized {
            given: name.to_string(),
            normalized,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn strips_leading_slash_and_dot_segments() {
        assert_eq!(normalize_entry_name("/home/x/./a.pdf").unwrap(), "home/x/a.pdf");
        assert_eq!(normalize_entry_name("a//b/").unwrap(), "a/b");
        assert_eq!(normalize_entry_name("plain.txt").unwrap(), "plain.txt");
    }

    #[test]
    fn dotdot_and_empty_are_errors() {
        assert_eq!(
            normalize_entry_name("a/../b"),
            Err(EntryNameError::DotDot("a/../b".to_string()))
        );
        assert_eq!(
            normalize_entry_name("/./"),
            Err(EntryNameError::Empty("/./".to_string()))
        );
        assert!(matches!(
            normalize_entry_name("a\\b"),
            Err(EntryNameError::BadCharacter(_))
        ));
    }

    #[test]
    fn validate_rejects_unnormalized_names() {
        assert!(validate_entry_name("dir/a.pdf").is_ok());
        assert!(matches!(
            validate_entry_name("/dir/a.pdf"),
            Err(EntryNameError::NotNormalized { .. })
        ));
        assert!(matches!(
            validate_entry_name("dir/../a"),
            Err(EntryNameError::DotDot(_))
        ));
    }
}
