//! The checkout manifest: `$XDG_RUNTIME_DIR/lokr/checkouts/<id>.json`, next to the checkout dir
//! `<id>/`.
//!
//! ```json
//! { "id": "a1b2c3d4", "archive": "/abs/path/x.7z", "expires-at": "2026-11-27T18:00:00Z",
//!   "entries": { "dir/file.pdf": "<sha256>" },
//!   "archive-stamp": { "dev": 64769, "ino": 1234, "size": 4096, "mtime-ns": 1795802400000000000 },
//!   "lokr-unlinked": false, "publish-unconfirmed": false }
//! ```
//!
//! `entries` holds, per file, the SHA-256 the archive holds for it: the content at checkout, then
//! the content of each successful write-back. A file in the checkout that differs from its entry
//! (or has none) is an unsaved edit; an entry with no file is a deletion. Saved atomically: a temp
//! file, fsync, rename.
//!
//! `archive-stamp` and `lokr-unlinked` authorize `checkin --prune`: the stamp is the archive's at
//! extract (kept through reuse and expiry extension, and moved only by this checkout's own
//! write-backs), and `lokr-unlinked` is set and saved before lokr itself removes any file from
//! the checkout dir, and never cleared. A manifest written before either existed loads with no
//! stamp and `lokr-unlinked` false; with no stamp, prune refuses.
//!
//! `publish-unconfirmed` is set when a write-back of this checkout published but its fsync failed
//! (`PublishedUncertain`), and cleared once a later write-back confirms the archive is durable. While
//! it is set, a settle writes back (with nothing to add, that is the confirming fsync) even when
//! there is nothing to write or prune, so the checkout is never removed before the confirmation.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eyre::{Context, Result, bail, eyre};
use lokr_core::digest::Sha256Digest;
use lokr_core::engine::ArchiveStamp;
use lokr_ipc::is_checkout_id;
use serde::{Deserialize, Serialize};

const MANIFEST_SUFFIX: &str = ".json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub id: String,
    pub archive: PathBuf,
    pub expires_at: SystemTime,
    pub entries: BTreeMap<String, Sha256Digest>,
    /// The archive's stamp the checkout was extracted from, or last wrote back over. `None` for a
    /// manifest from before stamps: prune refuses.
    pub archive_stamp: Option<ArchiveStamp>,
    /// lokr removed files from the checkout dir itself (a settlement that gave up partway): what is
    /// missing may not be the user's deletions, so prune refuses.
    pub lokr_unlinked: bool,
    /// A write-back of this checkout published but its durability was not confirmed: the next
    /// settle must confirm it before the checkout goes.
    pub publish_unconfirmed: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct ManifestFile {
    id: String,
    archive: String,
    expires_at: String,
    entries: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive_stamp: Option<StampFile>,
    #[serde(default)]
    lokr_unlinked: bool,
    #[serde(default)]
    publish_unconfirmed: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct StampFile {
    dev: u64,
    ino: u64,
    size: u64,
    mtime_ns: i128,
}

impl From<ArchiveStamp> for StampFile {
    fn from(stamp: ArchiveStamp) -> Self {
        Self {
            dev: stamp.dev,
            ino: stamp.ino,
            size: stamp.size,
            mtime_ns: stamp.mtime_ns,
        }
    }
}

impl From<StampFile> for ArchiveStamp {
    fn from(file: StampFile) -> Self {
        Self {
            dev: file.dev,
            ino: file.ino,
            size: file.size,
            mtime_ns: file.mtime_ns,
        }
    }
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
    name.strip_suffix(MANIFEST_SUFFIX).filter(|id| is_checkout_id(id))
}

/// The checkout id a manifest temp file name stands for.
pub fn id_of_temp_name(name: &str) -> Option<&str> {
    name.strip_prefix('.')
        .and_then(|rest| rest.strip_suffix(".json.tmp"))
        .filter(|id| is_checkout_id(id))
}

/// The deadline of a checkout made at `now` for `duration`: rounded up to whole seconds (what the
/// manifest stores, so the in-memory deadline equals the file's, and never earlier than asked for)
/// and checked to fit the manifest's RFC 3339 form. An error here comes before any extract.
pub fn deadline(now: SystemTime, duration: Duration) -> Result<SystemTime> {
    let too_long = || {
        eyre!(
            "a checkout duration of {} is too long",
            humantime::format_duration(duration)
        )
    };
    let exact = now
        .checked_add(duration)
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .ok_or_else(too_long)?;
    let secs = exact.as_secs() + u64::from(exact.subsec_nanos() > 0);
    let deadline = UNIX_EPOCH.checked_add(Duration::from_secs(secs)).ok_or_else(too_long)?;
    try_format_time(deadline).map_err(|_| too_long())?;
    Ok(deadline)
}

/// RFC 3339 in whole seconds, or an error for a time the format cannot hold (past year 9999).
pub fn try_format_time(time: SystemTime) -> Result<String> {
    let mut text = String::new();
    write!(text, "{}", humantime::format_rfc3339_seconds(time))
        .map_err(|_| eyre!("{time:?} cannot be written as an RFC 3339 time"))?;
    Ok(text)
}

/// [`try_format_time`] for a deadline already checked by [`deadline`] or read from a manifest.
pub fn format_time(time: SystemTime) -> String {
    try_format_time(time).unwrap_or_else(|e| format!("{e}"))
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
            archive_stamp: self.archive_stamp.map(StampFile::from),
            lokr_unlinked: self.lokr_unlinked,
            publish_unconfirmed: self.publish_unconfirmed,
        };
        Ok(serde_json::to_string_pretty(&file)?)
    }

    pub fn from_json(text: &str) -> Result<Self> {
        let file: ManifestFile = serde_json::from_str(text).context("malformed checkout manifest")?;
        if !is_checkout_id(&file.id) {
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
            archive_stamp: file.archive_stamp.map(ArchiveStamp::from),
            lokr_unlinked: file.lokr_unlinked,
            publish_unconfirmed: file.publish_unconfirmed,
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
            archive_stamp: Some(ArchiveStamp {
                dev: 64769,
                ino: 1234,
                size: 4096,
                mtime_ns: 1_795_802_400_123_456_789,
            }),
            lokr_unlinked: true,
            publish_unconfirmed: true,
        }
    }

    #[test]
    fn manifest_round_trips_in_the_documented_shape() {
        let manifest = sample();
        let json = manifest.to_json().unwrap();
        assert!(json.contains("\"expires-at\": \"2026-11-27T18:00:00Z\""), "{json}");
        assert!(json.contains(&format!("\"dir/file.pdf\": \"{}\"", Sha256Digest::of(b"pdf").to_hex())));
        assert!(json.contains("\"mtime-ns\": 1795802400123456789"), "{json}");
        assert!(json.contains("\"lokr-unlinked\": true"), "{json}");
        assert!(json.contains("\"publish-unconfirmed\": true"), "{json}");
        assert_eq!(Manifest::from_json(&json).unwrap(), manifest);
    }

    /// A manifest saved before `archive-stamp` and `lokr-unlinked` existed (a checkout that
    /// outlived an upgrade) loads with no stamp, so prune refuses it rather than the daemon
    /// leaving the checkout untracked.
    #[test]
    fn a_manifest_without_the_prune_fields_loads_with_no_stamp() {
        let old = format!(
            "{{\"id\": \"a1b2c3d4\", \"archive\": \"/abs/path/x.7z\", \"expires-at\": \"2026-11-27T18:00:00Z\", \"entries\": {{\"a\": \"{}\"}}}}",
            Sha256Digest::of(b"a").to_hex()
        );
        let manifest = Manifest::from_json(&old).unwrap();
        assert_eq!(manifest.archive_stamp, None);
        assert!(!manifest.lokr_unlinked);
        assert!(!manifest.publish_unconfirmed);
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
            good.replace("\"mtime-ns\"", "\"mtime\""),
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
    fn manifest_names_carry_the_id() {
        assert_eq!(id_of_manifest_name("0123abcd.json"), Some("0123abcd"));
        assert_eq!(id_of_manifest_name("0123abcd.jso"), None);
        assert_eq!(id_of_temp_name(".0123abcd.json.tmp"), Some("0123abcd"));
        assert_eq!(id_of_temp_name("0123abcd.json.tmp"), None);
    }

    #[test]
    fn deadline_rounds_up_to_whole_seconds() {
        let now = UNIX_EPOCH + Duration::from_millis(1_500);
        assert_eq!(
            deadline(now, Duration::from_millis(1)).unwrap(),
            UNIX_EPOCH + Duration::from_secs(2)
        );
        let whole = UNIX_EPOCH + Duration::from_secs(10);
        assert_eq!(
            deadline(whole, Duration::from_secs(5)).unwrap(),
            UNIX_EPOCH + Duration::from_secs(15)
        );
    }

    /// Audit round 3 finding 8: a deadline that overflows `SystemTime` or lands past year 9999
    /// (where the manifest's RFC 3339 form ends) is an error, not a panic.
    #[test]
    fn deadline_out_of_range_is_an_error() {
        let now = SystemTime::now();
        let ten_thousand_years = Duration::from_secs(10_000 * 366 * 86_400);
        for duration in [Duration::MAX, ten_thousand_years] {
            let err = deadline(now, duration).unwrap_err();
            assert!(err.to_string().contains("is too long"), "{err}");
        }
    }
}
