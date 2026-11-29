//! Structured output for `ls` and `status`: YAML on a tty, JSON when piped, `--format` to override
//! (the house rule, as second-brain's `output.rs`).

use clap::ValueEnum;
use eyre::{Context, Result};
use lokr_ipc::{ListedEntry, ListedKind};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "kebab-case")]
pub enum Format {
    Yaml,
    Json,
}

/// The explicit `--format`, else YAML on a tty and JSON when piped.
pub fn resolve_format(explicit: Option<Format>, stdout_is_tty: bool) -> Format {
    match explicit {
        Some(format) => format,
        None if stdout_is_tty => Format::Yaml,
        None => Format::Json,
    }
}

/// `value` as text ending in exactly one newline.
pub fn render<T: Serialize>(value: &T, format: Format) -> Result<String> {
    log::debug!("render: format={format:?}");
    match format {
        Format::Yaml => serde_yaml::to_string(value).context("cannot render yaml"),
        Format::Json => {
            let mut text = serde_json::to_string(value).context("cannot render json")?;
            text.push('\n');
            Ok(text)
        }
    }
}

/// A byte count in 1024 steps: `512 B`, `1.50 KiB`, `3.00 MiB`.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// The `ls` document: `entries`, and `more` only when the daemon cut the list.
#[derive(Serialize)]
struct Listing<S: Serialize> {
    entries: Vec<Row<S>>,
    #[serde(skip_serializing_if = "is_zero")]
    more: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// A directory carries no size.
#[derive(Serialize)]
struct Row<S: Serialize> {
    name: String,
    kind: ListedKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<S>,
}

/// The full stdout of `lokr ls`. YAML sizes are humanized, JSON sizes are bytes.
pub fn render_listing(entries: &[ListedEntry], more: u64, format: Format) -> Result<String> {
    let sized = |entry: &ListedEntry| entry.kind == ListedKind::File;
    match format {
        Format::Yaml => render(
            &Listing {
                entries: entries
                    .iter()
                    .map(|e| Row {
                        name: e.name.clone(),
                        kind: e.kind,
                        size: sized(e).then(|| human_bytes(e.size)),
                    })
                    .collect(),
                more,
            },
            format,
        ),
        Format::Json => render(
            &Listing {
                entries: entries
                    .iter()
                    .map(|e| Row {
                        name: e.name.clone(),
                        kind: e.kind,
                        size: sized(e).then_some(e.size),
                    })
                    .collect(),
                more,
            },
            format,
        ),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn file(name: &str, size: u64) -> ListedEntry {
        ListedEntry {
            name: name.to_string(),
            kind: ListedKind::File,
            size,
        }
    }

    fn dir(name: &str) -> ListedEntry {
        ListedEntry {
            name: name.to_string(),
            kind: ListedKind::Dir,
            size: 0,
        }
    }

    #[test]
    fn explicit_format_beats_the_tty_and_the_pipe_picks_json() {
        assert_eq!(resolve_format(None, true), Format::Yaml);
        assert_eq!(resolve_format(None, false), Format::Json);
        assert_eq!(resolve_format(Some(Format::Json), true), Format::Json);
        assert_eq!(resolve_format(Some(Format::Yaml), false), Format::Yaml);
    }

    #[test]
    fn format_parses_any_case() {
        assert_eq!(Format::from_str("YAML", true), Ok(Format::Yaml));
        assert_eq!(Format::from_str("Json", true), Ok(Format::Json));
        assert!(Format::from_str("toml", true).is_err());
    }

    #[test]
    fn human_bytes_steps_by_1024() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(1024), "1.00 KiB");
        assert_eq!(human_bytes(1536), "1.50 KiB");
        assert_eq!(human_bytes(3 * 1024 * 1024), "3.00 MiB");
    }

    #[test]
    fn empty_listing_prints_an_empty_entries_list() {
        assert_eq!(render_listing(&[], 0, Format::Yaml).unwrap(), "entries: []\n");
        assert_eq!(render_listing(&[], 0, Format::Json).unwrap(), "{\"entries\":[]}\n");
    }

    #[test]
    fn yaml_humanizes_sizes_and_json_keeps_bytes() {
        let entries = [dir("trip"), file("trip/a.jpg", 2048)];
        let yaml = render_listing(&entries, 3, Format::Yaml).unwrap();
        assert_eq!(
            yaml,
            "entries:\n- name: trip\n  kind: dir\n- name: trip/a.jpg\n  kind: file\n  size: 2.00 KiB\nmore: 3\n"
        );
        let json = render_listing(&entries, 0, Format::Json).unwrap();
        assert_eq!(
            json,
            "{\"entries\":[{\"name\":\"trip\",\"kind\":\"dir\"},{\"name\":\"trip/a.jpg\",\"kind\":\"file\",\"size\":2048}]}\n"
        );
    }
}
