//! `--for` is checked in the CLI, so a typo is named before anything is sent.

use eyre::{Context, Result};

/// `text` unchanged when humantime parses it; an error naming the accepted form otherwise.
pub fn checked(text: &str) -> Result<String> {
    log::debug!("checked: {text:?}");
    humantime::parse_duration(text)
        .with_context(|| format!("bad duration {text:?}; use a number and a unit, like 30m"))?;
    Ok(text.to_string())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_humantime_duration_passes_through() {
        assert_eq!(checked("30m").unwrap(), "30m");
        assert_eq!(checked("1h 30m").unwrap(), "1h 30m");
    }

    #[test]
    fn a_typo_names_the_accepted_form() {
        let err = format!("{:#}", checked("banana").unwrap_err());
        assert!(
            err.contains("bad duration \"banana\"; use a number and a unit, like 30m"),
            "{err}"
        );
    }
}
