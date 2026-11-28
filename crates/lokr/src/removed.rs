//! `lokr rm`'s stdout: `<archive>: removed N`, one indented line per listed name, then
//! `  ... and M more` when the daemon listed only some. An entry name can hold any character but
//! NUL, so control characters are escaped: a name cannot move the cursor or fake a line.

/// The full stdout of a successful `lokr rm`, every line ending in `\n`.
pub fn render(archive: &str, removed: u64, names: &[String], more: u64) -> String {
    let mut out = format!("{archive}: removed {removed}\n");
    for name in names {
        out.push_str(&format!("  {}\n", escape_control(name)));
    }
    if more > 0 {
        out.push_str(&format!("  ... and {more} more\n"));
    }
    out
}

/// `name` with each control character written as its Rust escape (`\n`, `\t`, `\u{1b}`); every
/// other character, a backslash included, as is.
pub fn escape_control(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_every_name_and_no_more_line_when_all_fit() {
        assert_eq!(
            render("/w/box.7z", 2, &["a.pdf".to_string(), "docs/b.pdf".to_string()], 0),
            "/w/box.7z: removed 2\n  a.pdf\n  docs/b.pdf\n"
        );
    }

    #[test]
    fn counts_the_names_not_listed() {
        assert_eq!(
            render("/w/box.7z", 5, &["a".to_string()], 4),
            "/w/box.7z: removed 5\n  a\n  ... and 4 more\n"
        );
    }

    #[test]
    fn control_characters_are_escaped() {
        assert_eq!(escape_control("a\nb\tc\u{1b}[2Jd\u{7f}"), "a\\nb\\tc\\u{1b}[2Jd\\u{7f}");
        assert_eq!(escape_control("résumé [1].pdf"), "résumé [1].pdf");
        assert_eq!(
            render("/b.7z", 1, &["evil\nfake: removed 0".to_string()], 0),
            "/b.7z: removed 1\n  evil\\nfake: removed 0\n"
        );
    }
}
