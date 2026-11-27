//! lokr wire contract: newline-delimited JSON between `lokr` and `lokr-daemon`.
//!
//! Every message is an [`Envelope`]: a `version` field plus the tagged body.

#![deny(clippy::unwrap_used)]

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub const PROTOCOL_VERSION: u32 = 1;

/// Longest accepted line, newline excluded. The daemon refuses anything longer.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;

/// Bound on reading a request line and on writing either side's line: a peer that connects and
/// stalls must not hold a connection open forever.
pub const IO_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Request {
    Unlock {
        archive: String,
        /// Zeroed on drop on both sides of the socket.
        password: Zeroizing<String>,
    },
    Add {
        archive: String,
        paths: Vec<String>,
        cwd: String,
    },
    Checkout {
        archive: String,
        /// humantime string; `None` means the daemon's configured default.
        duration: Option<String>,
    },
    Checkin {
        id: String,
    },
    Merge {
        src: String,
        dst: String,
    },
    Status,
}

/// Hand-written so a logged request can never carry the password.
impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Request::Unlock { archive, .. } => f
                .debug_struct("Unlock")
                .field("archive", archive)
                .field("password", &format_args!("<redacted>"))
                .finish(),
            Request::Add { archive, paths, cwd } => f
                .debug_struct("Add")
                .field("archive", archive)
                .field("paths", paths)
                .field("cwd", cwd)
                .finish(),
            Request::Checkout { archive, duration } => f
                .debug_struct("Checkout")
                .field("archive", archive)
                .field("duration", duration)
                .finish(),
            Request::Checkin { id } => f.debug_struct("Checkin").field("id", id).finish(),
            Request::Merge { src, dst } => f.debug_struct("Merge").field("src", src).field("dst", dst).finish(),
            Request::Status => f.write_str("Status"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Response {
    Ok { result: OpResult },
    NeedPassword { archive: String, create: bool },
    Error { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum OpResult {
    Unlocked,
    Added {
        added: u32,
        replaced: u32,
        unchanged: u32,
    },
    CheckedOut {
        id: String,
        dir: String,
        expires_at: String,
    },
    CheckedIn {
        id: String,
    },
    Merged {
        added: u32,
        renamed: u32,
        deduped: u32,
    },
    Status(StatusReport),
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StatusReport {
    /// Archive paths only, never key material.
    pub unlocked: Vec<String>,
    pub checkouts: Vec<CheckoutInfo>,
    pub watchers: Vec<WatcherInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutInfo {
    pub id: String,
    pub archive: String,
    pub expires_at: String,
    pub unsaved_edits: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatcherInfo {
    pub path: String,
    pub archive: String,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope<T> {
    pub version: u32,
    #[serde(flatten)]
    pub body: T,
}

impl<T> Envelope<T> {
    pub fn new(body: T) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            body,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    TooLong { len: usize },
    VersionMismatch { ours: u32, theirs: u32 },
    Malformed(String),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WireError::TooLong { len } => write!(f, "line of {len} bytes exceeds the {MAX_LINE_BYTES} byte limit"),
            WireError::VersionMismatch { ours, theirs } => {
                write!(f, "protocol version mismatch: ours is {ours}, peer sent {theirs}")
            }
            WireError::Malformed(why) => write!(f, "malformed message: {why}"),
        }
    }
}

impl std::error::Error for WireError {}

/// Serialize one message as a single line ending in `\n`.
pub fn encode_line<T: Serialize>(body: T) -> Result<String, WireError> {
    let mut line = serde_json::to_string(&Envelope::new(body)).map_err(|e| WireError::Malformed(e.to_string()))?;
    line.push('\n');
    Ok(line)
}

/// Serialize one message as a single line ending in `\n`, appended to `out`. A caller that
/// sends a password passes a `Zeroizing` buffer reserved with [`MAX_LINE_BYTES`] + 1 bytes, so
/// the line never reallocates and leaves no unzeroed copy behind. A line over the cap is an error.
pub fn encode_line_into<T: Serialize>(body: T, out: &mut Vec<u8>) -> Result<(), WireError> {
    let start = out.len();
    serde_json::to_writer(&mut *out, &Envelope::new(body)).map_err(|e| WireError::Malformed(e.to_string()))?;
    let len = out.len() - start;
    if len > MAX_LINE_BYTES {
        return Err(WireError::TooLong { len });
    }
    out.push(b'\n');
    Ok(())
}

/// Parse one line (trailing newline optional), enforcing the length cap and the version.
pub fn decode_line<T: for<'de> Deserialize<'de>>(line: &str) -> Result<T, WireError> {
    let line = line.strip_suffix('\n').unwrap_or(line);
    if line.len() > MAX_LINE_BYTES {
        return Err(WireError::TooLong { len: line.len() });
    }
    let value: serde_json::Value = serde_json::from_str(line).map_err(|e| WireError::Malformed(e.to_string()))?;
    let theirs = value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| WireError::Malformed("missing numeric `version`".to_string()))?;
    if theirs != u64::from(PROTOCOL_VERSION) {
        return Err(WireError::VersionMismatch {
            ours: PROTOCOL_VERSION,
            theirs: u32::try_from(theirs).unwrap_or(u32::MAX),
        });
    }
    let envelope: Envelope<T> = serde_json::from_value(value).map_err(|e| WireError::Malformed(e.to_string()))?;
    Ok(envelope.body)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
