//! Shape of `systemd/lokr-daemon.service`. The unit is parsed as plain INI; `systemd-analyze verify`
//! is not used because it fails until the binary is installed.

use std::collections::BTreeMap;
use std::path::PathBuf;

type Sections = BTreeMap<String, Vec<(String, String)>>;

fn unit_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../systemd/lokr-daemon.service")
}

fn parse(text: &str) -> Sections {
    let mut sections = Sections::new();
    let mut current: Option<String> = None;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = Some(name.to_string());
            sections.entry(name.to_string()).or_default();
        } else if let (Some(section), Some((key, value))) = (&current, line.split_once('=')) {
            sections
                .get_mut(section)
                .expect("section was inserted when its header was read")
                .push((key.trim().to_string(), value.trim().to_string()));
        } else {
            panic!("unparseable unit line: {line:?}");
        }
    }
    sections
}

fn values<'a>(sections: &'a Sections, section: &str, key: &str) -> Vec<&'a str> {
    sections
        .get(section)
        .map(|entries| {
            entries
                .iter()
                .filter(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
                .collect()
        })
        .unwrap_or_default()
}

fn one<'a>(sections: &'a Sections, section: &str, key: &str) -> &'a str {
    let found = values(sections, section, key);
    assert_eq!(
        found.len(),
        1,
        "[{section}] {key} must appear exactly once, found {found:?}"
    );
    found[0]
}

#[test]
fn unit_file_shape() {
    let text = std::fs::read_to_string(unit_path()).expect("read systemd/lokr-daemon.service");
    let unit = parse(&text);

    assert_eq!(one(&unit, "Service", "Type"), "simple");
    assert_eq!(one(&unit, "Service", "Restart"), "always");
    assert_eq!(one(&unit, "Install", "WantedBy"), "default.target");
    assert_eq!(one(&unit, "Service", "TimeoutStopSec"), "5min");
    let exec = one(&unit, "Service", "ExecStart");
    assert!(
        exec.ends_with("/lokr-daemon"),
        "ExecStart must end in /lokr-daemon: {exec}"
    );
    for (section, entries) in &unit {
        assert!(
            entries
                .iter()
                .all(|(key, _)| key != "Environment" && key != "EnvironmentFile"),
            "[{section}] must carry no Environment line"
        );
    }
}

#[test]
fn parse_reads_sections_and_keys() {
    let unit = parse("# c\n[A]\nk = v\nk=w\n\n[B]\nz=1\n");
    assert_eq!(values(&unit, "A", "k"), ["v", "w"]);
    assert_eq!(one(&unit, "B", "z"), "1");
    assert!(values(&unit, "B", "missing").is_empty());
}

#[test]
#[should_panic(expected = "unparseable unit line")]
fn parse_rejects_a_line_outside_any_section() {
    parse("Type=simple\n");
}
