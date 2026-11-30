//! Structured output for `ls` and `status`: YAML on a tty, JSON when piped, `--format` to override
//! (the house rule, as second-brain's `output.rs`).

use clap::ValueEnum;
use eyre::{Context, Result};
use lokr_ipc::{ListedEntry, ListedKind, MemoryLock};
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

/// `status`'s `memory` field. JSON is for scripts and carries the wire shape (`"locked"`,
/// `{"not-locked":{"limit":8388608}}`); YAML is for a person and says it in words.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum MemoryView {
    Wire(MemoryLock),
    Words(String),
}

impl MemoryView {
    pub fn of(memory: MemoryLock, format: Format) -> Self {
        match (format, memory) {
            (Format::Json, memory) => Self::Wire(memory),
            (Format::Yaml, MemoryLock::Locked) => Self::Words("locked".to_string()),
            (Format::Yaml, MemoryLock::NotLocked { limit }) => Self::Words(format!(
                "not locked (RLIMIT_MEMLOCK is {}; see README \"Swap and hibernation\")",
                exact_bytes(limit)
            )),
        }
    }
}

/// A byte count in the largest 1024 unit that divides it exactly (`8 MiB`, `64 KiB`, `1000 B`),
/// for a limit a person compares against a config value; [`human_bytes`] rounds.
pub fn exact_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes;
    let mut unit = 0;
    while value != 0 && value.is_multiple_of(1024) && unit < UNITS.len() - 1 {
        value /= 1024;
        unit += 1;
    }
    format!("{value} {}", UNITS[unit])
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
    fn exact_bytes_uses_the_largest_unit_that_divides() {
        assert_eq!(exact_bytes(0), "0 B");
        assert_eq!(exact_bytes(1000), "1000 B");
        assert_eq!(exact_bytes(65_536), "64 KiB");
        assert_eq!(exact_bytes(8_388_608), "8 MiB");
        assert_eq!(exact_bytes(8_388_608 + 1024), "8193 KiB");
    }

    #[derive(Serialize)]
    struct Doc {
        memory: MemoryView,
    }

    fn memory(memory: MemoryLock, format: Format) -> String {
        render(
            &Doc {
                memory: MemoryView::of(memory, format),
            },
            format,
        )
        .unwrap()
    }

    #[test]
    fn memory_is_words_in_yaml_and_the_wire_shape_in_json() {
        let not_locked = MemoryLock::NotLocked { limit: 8_388_608 };
        assert_eq!(memory(MemoryLock::Locked, Format::Yaml), "memory: locked\n");
        assert_eq!(
            memory(not_locked, Format::Yaml),
            "memory: not locked (RLIMIT_MEMLOCK is 8 MiB; see README \"Swap and hibernation\")\n"
        );
        assert_eq!(memory(MemoryLock::Locked, Format::Json), "{\"memory\":\"locked\"}\n");
        assert_eq!(
            memory(not_locked, Format::Json),
            "{\"memory\":{\"not-locked\":{\"limit\":8388608}}}\n"
        );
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
