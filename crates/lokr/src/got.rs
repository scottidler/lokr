//! `lokr get`'s stdout: `<archive>: wrote N into <dir>`, one indented line per listed path written
//! (relative to `<dir>`), then `  ... and M more` when the daemon listed only some. Control
//! characters in a name are escaped, as `rm` escapes them.

use crate::removed::escape_control;

/// The full stdout of a successful `lokr get`, every line ending in `\n`.
pub fn render(archive: &str, dir: &str, written: u64, names: &[String], more: u64) -> String {
    let mut out = format!("{archive}: wrote {written} into {dir}\n");
    for name in names {
        out.push_str(&format!("  {}\n", escape_control(name)));
    }
    if more > 0 {
        out.push_str(&format!("  ... and {more} more\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_dir_and_every_written_entry() {
        assert_eq!(
            render(
                "/w/box.7z",
                "/out",
                2,
                &["a.jpg".to_string(), "trip/b.jpg".to_string()],
                0
            ),
            "/w/box.7z: wrote 2 into /out\n  a.jpg\n  trip/b.jpg\n"
        );
    }

    #[test]
    fn counts_the_names_not_listed_and_escapes_control_characters() {
        assert_eq!(
            render("/b.7z", "/o", 3, &["evil\nfake".to_string()], 2),
            "/b.7z: wrote 3 into /o\n  evil\\nfake\n  ... and 2 more\n"
        );
    }
}
