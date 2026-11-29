//! `lokr mv`'s stdout: `<archive>: moved N`, one `  <old> -> <new>` line per listed entry, then
//! `  ... and M more` when the daemon listed only some. Names are escaped as `rm` escapes them.

use lokr_ipc::MovedEntry;

use crate::removed::escape_control;

/// The full stdout of a successful `lokr mv`, every line ending in `\n`.
pub fn render(archive: &str, moved: u64, entries: &[MovedEntry], more: u64) -> String {
    let mut out = format!("{archive}: moved {moved}\n");
    for entry in entries {
        out.push_str(&format!(
            "  {} -> {}\n",
            escape_control(&entry.from),
            escape_control(&entry.to)
        ));
    }
    if more > 0 {
        out.push_str(&format!("  ... and {more} more\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(from: &str, to: &str) -> MovedEntry {
        MovedEntry {
            from: from.to_string(),
            to: to.to_string(),
        }
    }

    #[test]
    fn lists_each_rename() {
        assert_eq!(
            render(
                "~/box.7z",
                2,
                &[pair("trip", "2024/trip"), pair("trip/a.jpg", "2024/trip/a.jpg")],
                0
            ),
            "~/box.7z: moved 2\n  trip -> 2024/trip\n  trip/a.jpg -> 2024/trip/a.jpg\n"
        );
    }

    #[test]
    fn counts_the_entries_not_listed_and_escapes_names() {
        assert_eq!(
            render("/b.7z", 3, &[pair("a\nb", "c")], 2),
            "/b.7z: moved 3\n  a\\nb -> c\n  ... and 2 more\n"
        );
    }
}
