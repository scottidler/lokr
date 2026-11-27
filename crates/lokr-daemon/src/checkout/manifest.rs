//! The checkout manifest: `$XDG_RUNTIME_DIR/lokr/checkouts/<id>.json`, next to the checkout dir
//! `<id>/`.
//!
//! ```json
//! { "id": "a1b2c3d4", "archive": "/abs/path/x.7z", "expires-at": "2026-11-27T18:00:00Z",
//!   "entries": { "dir/file.pdf": "<sha256>" } }
//! ```
//!
//! `entries` holds, per file, the SHA-256 the archive holds for it: the content at checkout, then
//! the content of each successful write-back. A file in the checkout that differs from its entry
//! (or has none) is an unsaved edit. Saved atomically: a temp file, fsync, rename.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eyre::{Context, Result, bail, eyre};
use lokr_core::digest::Sha256Digest;
use serde::{Deserialize, Serialize};

/// Checkout ids are 8 lowercase hex digits: safe as a file name, never a path.
pub const ID_LEN: usize = 8;

const MANIFEST_SUFFIX: &str = ".json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub id: String,
    pub archive: PathBuf,
    pub expires_at: SystemTime,
    pub entries: BTreeMap<String, Sha256Digest>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct ManifestFile {
    id: String,
    archive: String,
    expires_at: String,
    entries: BTreeMap<String, String>,
}

/// Whether `id` is a well-formed checkout id. Anything else is refused before it touches a path.
pub fn is_valid_id(id: &str) -> bool {
    id.len() == ID_LEN && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `<root>/<id>.json`.
pub fn manifest_path(root: &Path, id: &str) -> PathBuf {
    root.join(format!("{id}{MANIFEST_SUFFIX}"))
}

/// `<root>/.<id>.json.tmp`: where a manifest is written before its rename.
pub fn manifest_temp_path(root: &Path, id: &str) -> PathBuf {
    root.join(format!(".{id}{MANIFEST_SUFFIX}.tmp"))
}

/// The checkout id a manifest file name stands for.
pub fn id_of_manifest_name(name: &str) -> Option<&str> {
    name.strip_suffix(MANIFEST_SUFFIX).filter(|id| is_valid_id(id))
}

/// The checkout id a manifest temp file name stands for.
pub fn id_of_temp_name(name: &str) -> Option<&str> {
    name.strip_prefix('.')
        .and_then(|rest| rest.strip_suffix(".json.tmp"))
        .filter(|id| is_valid_id(id))
}

/// Whole seconds: what the manifest stores, so the in-memory deadline equals the file's.
pub fn whole_seconds(time: SystemTime) -> SystemTime {
    let secs = time.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    UNIX_EPOCH + Duration::from_secs(secs)
}

pub fn format_time(time: SystemTime) -> String {
    humantime::format_rfc3339_seconds(time).to_string()
}

impl Manifest {
    pub fn to_json(&self) -> Result<String> {
        let archive = self
            .archive
            .to_str()
            .ok_or_else(|| eyre!("archive path {} is not UTF-8", self.archive.display()))?
            .to_string();
        let file = ManifestFile {
            id: self.id.clone(),
            archive,
            expires_at: format_time(self.expires_at),
            entries: self
                .entries
                .iter()
                .map(|(name, d)| (name.clone(), d.to_hex()))
                .collect(),
        };
        Ok(serde_json::to_string_pretty(&file)?)
    }

    pub fn from_json(text: &str) -> Result<Self> {
        let file: ManifestFile = serde_json::from_str(text).context("malformed checkout manifest")?;
        if !is_valid_id(&file.id) {
            bail!("checkout manifest has a malformed id {:?}", file.id);
        }
        let archive = PathBuf::from(&file.archive);
        if !archive.is_absolute() {
            bail!(
                "checkout manifest {}: archive {} is not absolute",
                file.id,
                file.archive
            );
        }
        let expires_at = humantime::parse_rfc3339(&file.expires_at)
            .with_context(|| format!("checkout manifest {}: bad expires-at {:?}", file.id, file.expires_at))?;
        let mut entries = BTreeMap::new();
        for (name, hex) in file.entries {
            let digest = Sha256Digest::from_hex(&hex)
                .ok_or_else(|| eyre!("checkout manifest {}: bad digest for {name:?}", file.id))?;
            entries.insert(name, digest);
        }
        Ok(Self {
            id: file.id,
            archive,
            expires_at,
            entries,
        })
    }

    /// Read `path`; its id must match the file name.
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        let manifest = Self::from_json(&text).with_context(|| format!("in {}", path.display()))?;
        let named = path.file_name().and_then(|n| n.to_str()).and_then(id_of_manifest_name);
        if named != Some(manifest.id.as_str()) {
            bail!("{} holds checkout {}", path.display(), manifest.id);
        }
        Ok(manifest)
    }

    /// Write `<root>/<id>.json` atomically (temp, fsync, rename), mode 0600.
    pub fn save(&self, root: &Path) -> Result<()> {
        let json = self.to_json()?;
        let temp = manifest_temp_path(root, &self.id);
        let path = manifest_path(root, &self.id);
        let written = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&temp)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temp, &path)
        })();
        if let Err(e) = written {
            let _ = fs::remove_file(&temp);
            return Err(e).with_context(|| format!("cannot write {}", path.display()));
        }
        log::debug!("manifest: saved {}", path.display());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn sample() -> Manifest {
        Manifest {
            id: "a1b2c3d4".into(),
            archive: PathBuf::from("/abs/path/x.7z"),
            expires_at: UNIX_EPOCH + Duration::from_secs(1_795_802_400),
            entries: [("dir/file.pdf".to_string(), Sha256Digest::of(b"pdf"))]
                .into_iter()
                .collect(),
        }
    }

    #[test]
    fn manifest_round_trips_in_the_documented_shape() {
        let manifest = sample();
        let json = manifest.to_json().unwrap();
        assert!(json.contains("\"expires-at\": \"2026-11-27T18:00:00Z\""), "{json}");
        assert!(json.contains(&format!("\"dir/file.pdf\": \"{}\"", Sha256Digest::of(b"pdf").to_hex())));
        assert_eq!(Manifest::from_json(&json).unwrap(), manifest);
    }

    #[test]
    fn malformed_manifests_are_errors() {
        let good = sample().to_json().unwrap();
        for bad in [
            good.replace("a1b2c3d4", "../evil"),
            good.replace("/abs/path/x.7z", "rel.7z"),
            good.replace("2026-11-27T18:00:00Z", "tomorrow"),
            good.replace(&Sha256Digest::of(b"pdf").to_hex(), "zz"),
            good.replace("\"entries\"", "\"extra\": 1, \"entries\""),
        ] {
            assert!(Manifest::from_json(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn save_then_load_and_the_name_must_match_the_id() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = sample();
        manifest.save(dir.path()).unwrap();
        let path = manifest_path(dir.path(), "a1b2c3d4");
        assert_eq!(Manifest::load(&path).unwrap(), manifest);
        assert!(!manifest_temp_path(dir.path(), "a1b2c3d4").exists());
        let renamed = manifest_path(dir.path(), "00000000");
        fs::rename(&path, &renamed).unwrap();
        assert!(Manifest::load(&renamed).is_err());
    }

    #[test]
    fn ids_are_eight_lowercase_hex_digits() {
        assert!(is_valid_id("0123abcd"));
        for bad in ["0123abc", "0123abcde", "0123ABCD", "../../x1", "a1b2c3d/"] {
            assert!(!is_valid_id(bad), "{bad}");
        }
        assert_eq!(id_of_manifest_name("0123abcd.json"), Some("0123abcd"));
        assert_eq!(id_of_manifest_name("0123abcd.jso"), None);
        assert_eq!(id_of_temp_name(".0123abcd.json.tmp"), Some("0123abcd"));
        assert_eq!(id_of_temp_name("0123abcd.json.tmp"), None);
    }

    #[test]
    fn whole_seconds_truncates() {
        let t = UNIX_EPOCH + Duration::from_millis(1_500);
        assert_eq!(whole_seconds(t), UNIX_EPOCH + Duration::from_secs(1));
    }
}
