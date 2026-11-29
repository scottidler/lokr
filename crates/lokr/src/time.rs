//! Times on the CLI, in the user's local zone: `2026-11-28 17:07 PST`. The daemon speaks RFC 3339
//! UTC; the zone is applied here, where the user's `TZ` lives.

use std::ffi::CStr;
use std::time::{SystemTime, UNIX_EPOCH};

unsafe extern "C" {
    /// POSIX `tzset(3)`: re-reads `TZ`. The `libc` crate does not bind it.
    safe fn tzset();
}

const FORMAT: &CStr = c"%Y-%m-%d %H:%M %Z";

/// `rfc3339` (the daemon's UTC stamp) as local time. A stamp that does not parse is returned
/// as received and logged: the operation it describes already happened, so a display problem
/// must not turn it into a failure.
pub fn local(rfc3339: &str) -> String {
    log::debug!("local: {rfc3339}");
    let parsed = match humantime::parse_rfc3339(rfc3339) {
        Ok(time) => time,
        Err(e) => {
            log::warn!("local: cannot parse the time {rfc3339:?}: {e}");
            return rfc3339.to_string();
        }
    };
    match format_local(parsed) {
        Some(text) => text,
        None => {
            log::warn!("local: cannot convert {rfc3339:?} to local time");
            rfc3339.to_string()
        }
    }
}

/// `time_t` is `i64` on every 64-bit Linux target lokr builds for.
fn format_local(time: SystemTime) -> Option<String> {
    let seconds = match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).ok()?,
        Err(before) => i64::try_from(before.duration().as_secs()).ok()?.checked_neg()?,
    };
    tzset();
    // SAFETY: `tm` is plain data that `localtime_r` fills in. `strftime` writes at most
    // `buffer.len()` bytes and returns the count written, 0 on overflow; `FORMAT` is a
    // NUL-terminated C string.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&seconds, &mut tm).is_null() {
            return None;
        }
        let mut buffer = [0u8; 64];
        let written = libc::strftime(buffer.as_mut_ptr().cast(), buffer.len(), FORMAT.as_ptr(), &tm);
        if written == 0 {
            return None;
        }
        String::from_utf8(buffer[..written].to_vec()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `TZ` is process-wide, so every zone assertion lives in this one test.
    #[test]
    fn local_applies_the_tz_zone() {
        // SAFETY: the only test in this binary that touches the environment.
        unsafe { std::env::set_var("TZ", "America/Los_Angeles") };
        assert_eq!(local("2026-11-28T01:07:00Z"), "2026-11-27 17:07 PST");
        assert_eq!(local("2026-07-01T20:00:00Z"), "2026-07-01 13:00 PDT");
        unsafe { std::env::set_var("TZ", "UTC") };
        assert_eq!(local("2026-11-28T01:07:00Z"), "2026-11-28 01:07 UTC");
    }

    #[test]
    fn an_unparseable_stamp_is_returned_as_received() {
        assert_eq!(local("not a time"), "not a time");
    }
}
