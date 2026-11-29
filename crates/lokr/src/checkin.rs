//! `lokr checkin`'s stdout: `checked in <id>: N files written back`, a line per file kept both
//! ways, then what the checkout lost. With `--prune`: `<archive>: pruned N` and the deleted names.
//! Without it, when the checkout lost files: `N deleted in the checkout are still in the archive:`,
//! the names, and the `lokr rm` line that removes them. When lokr had removed unchanged files
//! from the checkout itself, it cannot tell the user's deletions from its own: it names none and
//! says so, so no `lokr rm` line ever names a file the user kept. Names are escaped as `rm`
//! escapes them.

use lokr_ipc::SavedAs;

use crate::removed::escape_control;

/// What a `CheckedIn` reply carries, with the archive already as [`lokr_core::display::shown`]
/// writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedIn<'a> {
    pub id: &'a str,
    pub archive: &'a str,
    pub written: u32,
    pub saved_as: &'a [SavedAs],
    pub deleted: &'a [String],
    pub deleted_more: u64,
    pub deleted_unknown: bool,
    pub pruned: u64,
}

/// The full stdout of a successful `lokr checkin`, every line ending in `\n`. `prune` is whether
/// `--prune` was given.
pub fn render(checked_in: &CheckedIn<'_>, prune: bool) -> String {
    let noun = if checked_in.written == 1 { "file" } else { "files" };
    let mut out = format!(
        "checked in {}: {} {noun} written back\n",
        checked_in.id, checked_in.written
    );
    for kept in checked_in.saved_as {
        out.push_str(&format!(
            "  {} changed in the archive since checkout; your version is saved as {}\n",
            kept.name, kept.saved_as
        ));
    }
    if checked_in.deleted_unknown {
        out.push_str(&format!(
            "lokr removed unchanged files from this checkout itself, so it cannot tell which files you deleted; they are still in the archive (lokr ls {})\n",
            shell_word(checked_in.archive)
        ));
    }
    let lost = u64::try_from(checked_in.deleted.len())
        .unwrap_or(u64::MAX)
        .saturating_add(checked_in.deleted_more);
    if lost == 0 {
        return out;
    }
    if prune {
        out.push_str(&format!("{}: pruned {}\n", checked_in.archive, checked_in.pruned));
        push_names(&mut out, checked_in);
        return out;
    }
    out.push_str(&format!("{lost} deleted in the checkout are still in the archive:\n"));
    push_names(&mut out, checked_in);
    let mut rm = format!("lokr rm {}", shell_word(checked_in.archive));
    if checked_in.deleted.iter().any(|name| name.starts_with('-')) {
        rm.push_str(" --");
    }
    for name in checked_in.deleted {
        rm.push(' ');
        rm.push_str(&shell_word(name));
    }
    out.push_str(&rm);
    out.push('\n');
    out
}

fn push_names(out: &mut String, checked_in: &CheckedIn<'_>) {
    for name in checked_in.deleted {
        out.push_str(&format!("  {}\n", escape_control(name)));
    }
    if checked_in.deleted_more > 0 {
        out.push_str(&format!("  ... and {} more\n", checked_in.deleted_more));
    }
}

/// `word` as one shell word: as is when it holds only characters no shell treats specially (a
/// leading `~/` is kept bare, so the shell expands it), otherwise single-quoted. Control
/// characters are escaped, as in the name lines.
fn shell_word(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "._-/+,:@%=".contains(c);
    let (home, rest) = match word.strip_prefix("~/") {
        Some(rest) => ("~/", rest),
        None => ("", word),
    };
    if !rest.is_empty() && rest.chars().all(plain) {
        return format!("{home}{rest}");
    }
    format!("{home}'{}'", escape_control(rest).replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    fn checked_in<'a>(deleted: &'a [String], deleted_more: u64, pruned: u64) -> CheckedIn<'a> {
        CheckedIn {
            id: "a1b2c3d4",
            archive: "~/box.7z",
            written: 1,
            saved_as: &[],
            deleted,
            deleted_more,
            deleted_unknown: false,
            pruned,
        }
    }

    #[test]
    fn nothing_lost_is_the_one_line() {
        assert_eq!(
            render(&checked_in(&[], 0, 0), false),
            "checked in a1b2c3d4: 1 file written back\n"
        );
        assert_eq!(
            render(&checked_in(&[], 0, 0), true),
            "checked in a1b2c3d4: 1 file written back\n"
        );
    }

    /// Staff-engineer audit, P2: lokr removed files from the checkout itself, so no names and no
    /// `lokr rm` line, and the reason instead.
    #[test]
    fn deletions_lokr_cannot_tell_apart_name_nothing_and_say_why() {
        let checked_in = CheckedIn {
            deleted_unknown: true,
            ..checked_in(&[], 0, 0)
        };
        assert_eq!(
            render(&checked_in, false),
            "checked in a1b2c3d4: 1 file written back\n\
             lokr removed unchanged files from this checkout itself, so it cannot tell which files you deleted; they are still in the archive (lokr ls ~/box.7z)\n"
        );
    }

    #[test]
    fn plain_checkin_lists_the_deleted_names_and_the_rm_line() {
        let deleted = names(&["d", "one.log"]);
        assert_eq!(
            render(&checked_in(&deleted, 0, 0), false),
            "checked in a1b2c3d4: 1 file written back\n\
             2 deleted in the checkout are still in the archive:\n  d\n  one.log\n\
             lokr rm ~/box.7z d one.log\n"
        );
    }

    #[test]
    fn prune_reports_the_entries_removed_and_the_names() {
        let deleted = names(&["d", "one.log"]);
        assert_eq!(
            render(&checked_in(&deleted, 0, 3), true),
            "checked in a1b2c3d4: 1 file written back\n~/box.7z: pruned 3\n  d\n  one.log\n"
        );
    }

    #[test]
    fn names_past_the_cap_are_counted() {
        let deleted = names(&["a"]);
        let out = render(&checked_in(&deleted, 4, 0), false);
        assert!(out.contains("5 deleted in the checkout"), "{out}");
        assert!(out.contains("  ... and 4 more\n"), "{out}");
        assert!(out.ends_with("lokr rm ~/box.7z a\n"), "{out}");
    }

    #[test]
    fn the_rm_line_quotes_names_a_shell_would_split() {
        let deleted = names(&["my notes.txt", "it's", "-x.txt"]);
        let out = render(&checked_in(&deleted, 0, 0), false);
        assert!(
            out.ends_with("lokr rm ~/box.7z -- 'my notes.txt' 'it'\\''s' -x.txt\n"),
            "{out}"
        );
    }

    #[test]
    fn shell_word_keeps_a_home_prefix_bare() {
        assert_eq!(shell_word("~/my box.7z"), "~/'my box.7z'");
        assert_eq!(shell_word("/abs/box.7z"), "/abs/box.7z");
        assert_eq!(shell_word("a\nb"), "'a\\nb'");
        assert_eq!(shell_word(""), "''");
    }
}
