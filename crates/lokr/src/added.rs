//! `lokr add`'s stdout: `<archive>: added N, replaced N, unchanged N`, one indented line per entry
//! the daemon listed, then `  ... and M more` when it listed only some. An entry kept both ways
//! reads `  <name>  (kept both: <original> already held different bytes)`. Names are escaped as
//! `rm` escapes them: a name cannot move the cursor or fake a line.

use lokr_ipc::AddedEntry;

use crate::removed::escape_control;

/// The full stdout of a successful `lokr add`, every line ending in `\n`.
pub fn render(archive: &str, added: u32, replaced: u32, unchanged: u32, entries: &[AddedEntry], more: u64) -> String {
    let mut out = format!("{archive}: added {added}, replaced {replaced}, unchanged {unchanged}\n");
    for entry in entries {
        match &entry.kept_both_of {
            None => out.push_str(&format!("  {}\n", escape_control(&entry.name))),
            Some(original) => out.push_str(&format!(
                "  {}  (kept both: {} already held different bytes)\n",
                escape_control(&entry.name),
                escape_control(original)
            )),
        }
    }
    if more > 0 {
        out.push_str(&format!("  ... and {more} more\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, kept_both_of: Option<&str>) -> AddedEntry {
        AddedEntry {
            name: name.to_string(),
            kept_both_of: kept_both_of.map(str::to_string),
        }
    }

    #[test]
    fn lists_each_added_name_and_a_kept_both_name_with_its_original() {
        let entries = [
            entry("a.txt", None),
            entry("notes.lokr-ba7816bf.txt", Some("notes.txt")),
        ];
        assert_eq!(
            render("/w/box.7z", 2, 0, 0, &entries, 0),
            "/w/box.7z: added 2, replaced 0, unchanged 0\n  a.txt\n  notes.lokr-ba7816bf.txt  (kept both: notes.txt already held different bytes)\n"
        );
    }

    #[test]
    fn counts_the_names_not_listed_and_escapes_control_characters() {
        assert_eq!(
            render("/b.7z", 3, 0, 0, &[entry("evil\nfake", None)], 2),
            "/b.7z: added 3, replaced 0, unchanged 0\n  evil\\nfake\n  ... and 2 more\n"
        );
        assert_eq!(
            render("/b.7z", 0, 0, 1, &[], 0),
            "/b.7z: added 0, replaced 0, unchanged 1\n"
        );
    }
}
