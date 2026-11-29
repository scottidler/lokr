//! The CLI's side of the socket: connect, send one request line, read one response line, and the
//! `NeedPassword` -> `Unlock` -> resend loop. With no daemon there is no fallback: crypto and keys
//! never run in the short-lived CLI.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use eyre::{Context, Result, bail};
use lokr_core::display::shown;
use lokr_ipc::{IO_TIMEOUT, MAX_LINE_BYTES, OpResult, Request, Response, decode_line, encode_line_into};
use zeroize::Zeroizing;

use crate::password::PasswordSource;

/// The error for a socket nobody answers on, naming the fix.
pub fn no_daemon(socket: &Path) -> String {
    format!(
        "no lokr daemon at {}; run lokr daemon install, or systemctl --user start lokr-daemon",
        socket.display()
    )
}

/// One request, one response.
pub trait Transport {
    fn send(&mut self, request: &Request) -> Result<Response>;
}

/// A new connection to the daemon's socket per request.
#[derive(Debug, Clone)]
pub struct SocketTransport {
    socket: PathBuf,
}

impl SocketTransport {
    pub fn new(socket: PathBuf) -> Self {
        Self { socket }
    }

    fn connect(&self) -> Result<UnixStream> {
        match UnixStream::connect(&self.socket) {
            Ok(stream) => Ok(stream),
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) => {
                log::debug!("connect: {}: {e}", self.socket.display());
                bail!(no_daemon(&self.socket))
            }
            Err(e) => Err(e).with_context(|| format!("cannot connect to {}", self.socket.display())),
        }
    }
}

impl SocketTransport {
    /// Fail with the no-daemon error before anything is prompted for: one `Status` round trip.
    pub fn ensure_running(&mut self) -> Result<()> {
        match self.send(&Request::Status)? {
            Response::Ok {
                result: OpResult::Status(_),
            } => Ok(()),
            Response::Error { message } => bail!(message),
            other => bail!("unexpected response to status: {other:?}"),
        }
    }
}

impl Transport for SocketTransport {
    /// The request line is built in a `Zeroizing` buffer reserved up front, so an `Unlock` line
    /// never reallocates and is zeroed on drop. The response has no read timeout: archive work
    /// takes as long as it takes.
    fn send(&mut self, request: &Request) -> Result<Response> {
        log::debug!("send: {request:?}");
        let mut stream = self.connect()?;
        stream
            .set_write_timeout(Some(IO_TIMEOUT))
            .context("cannot set the socket write timeout")?;
        let mut line = Zeroizing::new(Vec::with_capacity(MAX_LINE_BYTES + 1));
        encode_line_into(request, &mut line)?;
        stream
            .write_all(&line)
            .context("cannot send the request to lokr-daemon")?;
        drop(line);

        let mut reply = String::new();
        let limit = u64::try_from(MAX_LINE_BYTES + 1).unwrap_or(u64::MAX);
        BufReader::new(stream)
            .take(limit)
            .read_line(&mut reply)
            .context("cannot read the response from lokr-daemon")?;
        if reply.is_empty() {
            bail!("lokr-daemon closed the connection without a response");
        }
        let response = decode_line::<Response>(&reply)?;
        log::debug!("send: response {response:?}");
        Ok(response)
    }
}

/// Hand the daemon the password for `archive`, the canonical identity: the request carries it as
/// is, and the prompt names it as [`shown`] writes it. A wrong password is an error, never a
/// re-prompt.
pub fn unlock(
    transport: &mut dyn Transport,
    passwords: &mut dyn PasswordSource,
    archive: &str,
    create: bool,
) -> Result<()> {
    let password = passwords.password(&shown(archive), create)?;
    let request = Request::Unlock {
        archive: archive.to_string(),
        password,
    };
    match transport.send(&request)? {
        Response::Ok {
            result: OpResult::Unlocked,
        } => Ok(()),
        Response::Error { message } => bail!(message),
        other => bail!("unexpected response to unlock: {other:?}"),
    }
}

/// Send `request`; each `NeedPassword` prompts once for that archive, unlocks it, and resends. A
/// `NeedPassword` that names a checkout (a `checkin` by archive) makes the resend a checkin of that
/// checkout id, so a checkout an expiry finishes during the unlock is still the one checked in.
/// A `merge` across two passwords therefore prompts at most twice. The daemon asking again for an
/// archive it was just given a key for is an error, not a loop.
pub fn request_with_password(
    transport: &mut dyn Transport,
    passwords: &mut dyn PasswordSource,
    request: &Request,
) -> Result<OpResult> {
    let mut unlocked: Vec<String> = Vec::new();
    let mut resend: Option<Request> = None;
    loop {
        let current = resend.as_ref().unwrap_or(request);
        match transport.send(current)? {
            Response::Ok { result } => return Ok(result),
            Response::Error { message } => bail!(message),
            Response::NeedPassword {
                archive,
                create,
                checkout,
            } => {
                if unlocked.contains(&archive) {
                    bail!(
                        "lokr-daemon asked again for the password of {} after it was unlocked",
                        shown(&archive)
                    );
                }
                let by_id = match (checkout, current) {
                    (Some(id), Request::Checkin { prune, .. }) => Some(Request::Checkin {
                        id_or_archive: id,
                        prune: *prune,
                    }),
                    _ => None,
                };
                unlock(transport, passwords, &archive, create)?;
                unlocked.push(archive);
                if let Some(by_id) = by_id {
                    log::debug!("request_with_password: resending as {by_id:?}");
                    resend = Some(by_id);
                }
            }
        }
    }
}

/// `passwd`: `Ready` first, through the usual loop, so the current password is asked for (only
/// when no key is cached) before the new one; then the new password, twice; then `Passwd`. A
/// `NeedPassword` answer to `Passwd` means a `lock` dropped the key after `Ready`: an error, and
/// the new password is never resent.
pub fn passwd(transport: &mut dyn Transport, passwords: &mut dyn PasswordSource, archive: &str) -> Result<()> {
    let ready = Request::Ready {
        archive: archive.to_string(),
    };
    match request_with_password(transport, passwords, &ready)? {
        OpResult::Ready => {}
        other => bail!("unexpected response to ready: {other:?}"),
    }
    let request = Request::Passwd {
        archive: archive.to_string(),
        new_password: passwords.new_password(&shown(archive))?,
    };
    match transport.send(&request)? {
        Response::Ok {
            result: OpResult::Rekeyed,
        } => Ok(()),
        Response::NeedPassword { .. } => bail!("the key for {} was dropped; run lokr passwd again", shown(archive)),
        Response::Error { message } => bail!(message),
        other => bail!("unexpected response to passwd: {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::collections::VecDeque;

    use super::*;
    use crate::password::StdinPasswords;

    /// Replays canned responses and records what was sent (passwords included, for asserting).
    struct Scripted {
        replies: VecDeque<Response>,
        sent: Vec<String>,
    }

    impl Scripted {
        fn new(replies: Vec<Response>) -> Self {
            Self {
                replies: replies.into(),
                sent: Vec::new(),
            }
        }
    }

    impl Transport for Scripted {
        fn send(&mut self, request: &Request) -> Result<Response> {
            self.sent.push(match request {
                Request::Unlock { archive, password } => format!("unlock {archive} {}", password.as_str()),
                Request::Passwd { archive, new_password } => format!("passwd {archive} {}", new_password.as_str()),
                other => format!("{other:?}"),
            });
            Ok(self.replies.pop_front().expect("unscripted request"))
        }
    }

    fn need(archive: &str) -> Response {
        Response::NeedPassword {
            archive: archive.into(),
            create: false,
            checkout: None,
        }
    }

    fn checked_in() -> Response {
        Response::Ok {
            result: OpResult::CheckedIn {
                id: "a1b2c3d4".into(),
                archive: "/a.7z".into(),
                written: 0,
                saved_as: Vec::new(),
                deleted: vec!["one.log".into()],
                deleted_more: 0,
                deleted_unknown: false,
                pruned: 1,
            },
        }
    }

    /// A checkin by archive that needs a password is resent by the checkout id the daemon named,
    /// with `prune` kept.
    #[test]
    fn a_checkin_by_archive_is_resent_by_the_checkout_id_it_resolved_to() {
        let need_for_checkout = Response::NeedPassword {
            archive: "/a.7z".into(),
            create: false,
            checkout: Some("a1b2c3d4".into()),
        };
        let mut transport = Scripted::new(vec![need_for_checkout, unlocked(), checked_in()]);
        let mut passwords = StdinPasswords::new(&b"pw\n"[..]);
        let request = Request::Checkin {
            id_or_archive: "/a.7z".into(),
            prune: true,
        };
        let result = request_with_password(&mut transport, &mut passwords, &request).unwrap();
        assert!(matches!(result, OpResult::CheckedIn { pruned: 1, .. }));
        assert_eq!(
            transport.sent,
            [
                "Checkin { id_or_archive: \"/a.7z\", prune: true }",
                "unlock /a.7z pw",
                "Checkin { id_or_archive: \"a1b2c3d4\", prune: true }",
            ]
        );
    }

    /// Without a checkout named, the resend is the request as sent.
    #[test]
    fn a_checkin_with_no_checkout_named_is_resent_as_is() {
        let mut transport = Scripted::new(vec![need("/a.7z"), unlocked(), checked_in()]);
        let mut passwords = StdinPasswords::new(&b"pw\n"[..]);
        let request = Request::Checkin {
            id_or_archive: "a1b2c3d4".into(),
            prune: false,
        };
        request_with_password(&mut transport, &mut passwords, &request).unwrap();
        assert_eq!(transport.sent[0], transport.sent[2]);
    }

    fn unlocked() -> Response {
        Response::Ok {
            result: OpResult::Unlocked,
        }
    }

    fn merged() -> Response {
        Response::Ok {
            result: OpResult::Merged {
                added: 1,
                deduped: 0,
                renamed: Vec::new(),
            },
        }
    }

    fn merge() -> Request {
        Request::Merge {
            src: "/s.7z".into(),
            dst: "/d.7z".into(),
        }
    }

    #[test]
    fn need_password_unlocks_and_resends() {
        let mut transport = Scripted::new(vec![need("/s.7z"), unlocked(), need("/d.7z"), unlocked(), merged()]);
        let mut passwords = StdinPasswords::new(&b"src-pw\ndst-pw\n"[..]);
        let result = request_with_password(&mut transport, &mut passwords, &merge()).unwrap();
        assert!(matches!(result, OpResult::Merged { added: 1, .. }));
        assert_eq!(transport.sent.len(), 5);
        assert_eq!(transport.sent[1], "unlock /s.7z src-pw");
        assert_eq!(transport.sent[3], "unlock /d.7z dst-pw");
    }

    #[test]
    fn wrong_password_exits_without_reprompt() {
        let mut transport = Scripted::new(vec![
            need("/s.7z"),
            Response::Error {
                message: "wrong password for /s.7z".into(),
            },
        ]);
        let mut passwords = StdinPasswords::new(&b"bad\nnever-read\n"[..]);
        let err = request_with_password(&mut transport, &mut passwords, &merge()).unwrap_err();
        assert_eq!(err.to_string(), "wrong password for /s.7z");
        assert_eq!(transport.sent.len(), 2);
    }

    /// E1: the prompt names the archive as `shown` writes it; the unlock carries the canonical path.
    #[test]
    fn the_prompt_shows_the_archive_and_the_unlock_sends_it_canonical() {
        let home = std::env::home_dir().expect("a home dir");
        let archive = home.join("box.7z").display().to_string();
        let mut transport = Scripted::new(vec![need(&archive), unlocked(), merged()]);
        let mut passwords = StdinPasswords::new(&b"pw\n"[..]);
        request_with_password(&mut transport, &mut passwords, &merge()).unwrap();
        assert_eq!(transport.sent[1], format!("unlock {archive} pw"));

        let mut transport = Scripted::new(vec![need(&archive)]);
        let mut passwords = StdinPasswords::new(&b""[..]);
        let err = request_with_password(&mut transport, &mut passwords, &merge()).unwrap_err();
        assert_eq!(err.to_string(), "--password-stdin: no password for ~/box.7z");
    }

    #[test]
    fn repeated_need_password_for_same_archive_is_an_error() {
        let mut transport = Scripted::new(vec![need("/s.7z"), unlocked(), need("/s.7z")]);
        let mut passwords = StdinPasswords::new(&b"pw\n"[..]);
        let err = request_with_password(&mut transport, &mut passwords, &merge()).unwrap_err();
        assert!(err.to_string().contains("asked again"), "{err}");
    }

    #[test]
    fn missing_socket_is_the_no_daemon_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut transport = SocketTransport::new(dir.path().join("daemon.sock"));
        let err = transport.send(&Request::Status).unwrap_err();
        assert_eq!(err.to_string(), no_daemon(&dir.path().join("daemon.sock")));
    }

    #[test]
    fn the_no_daemon_message_names_the_socket_and_the_fix() {
        assert_eq!(
            no_daemon(Path::new("/run/user/1000/lokr/daemon.sock")),
            "no lokr daemon at /run/user/1000/lokr/daemon.sock; run lokr daemon install, or systemctl --user start lokr-daemon"
        );
    }

    #[test]
    fn stale_socket_is_the_no_daemon_error() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("daemon.sock");
        drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
        let err = SocketTransport::new(socket.clone()).send(&Request::Status).unwrap_err();
        assert_eq!(err.to_string(), no_daemon(&socket));
    }

    fn ready() -> Response {
        Response::Ok {
            result: OpResult::Ready,
        }
    }

    fn rekeyed() -> Response {
        Response::Ok {
            result: OpResult::Rekeyed,
        }
    }

    /// Cold cache: `Ready` asks, the current password unlocks, `Ready` again, then the new
    /// password (two lines) goes out in `Passwd`.
    #[test]
    fn passwd_asks_for_the_current_password_first_then_the_new_one_twice() {
        let mut transport = Scripted::new(vec![need("/a.7z"), unlocked(), ready(), rekeyed()]);
        let mut passwords = StdinPasswords::new(&b"old\nnew\nnew\n"[..]);
        passwd(&mut transport, &mut passwords, "/a.7z").unwrap();
        assert_eq!(
            transport.sent,
            vec![
                r#"Ready { archive: "/a.7z" }"#.to_string(),
                "unlock /a.7z old".to_string(),
                r#"Ready { archive: "/a.7z" }"#.to_string(),
                "passwd /a.7z new".to_string(),
            ]
        );
    }

    /// A cached key: no current password is read, only the new one.
    #[test]
    fn passwd_with_a_cached_key_reads_only_the_new_password() {
        let mut transport = Scripted::new(vec![ready(), rekeyed()]);
        let mut passwords = StdinPasswords::new(&b"new\nnew\n"[..]);
        passwd(&mut transport, &mut passwords, "/a.7z").unwrap();
        assert_eq!(transport.sent[1], "passwd /a.7z new");
    }

    /// A `lock` raced the `Ready`: the CLI stops and never resends the new password.
    #[test]
    fn passwd_answered_with_need_password_stops_without_resending() {
        let mut transport = Scripted::new(vec![ready(), need("/a.7z")]);
        let mut passwords = StdinPasswords::new(&b"new\nnew\nnever-read\n"[..]);
        let err = passwd(&mut transport, &mut passwords, "/a.7z").unwrap_err();
        assert_eq!(err.to_string(), "the key for /a.7z was dropped; run lokr passwd again");
        assert_eq!(transport.sent.len(), 2);
    }

    /// A mismatched new password is refused before `Passwd` is sent.
    #[test]
    fn passwd_with_mismatched_new_passwords_sends_nothing() {
        let mut transport = Scripted::new(vec![ready()]);
        let mut passwords = StdinPasswords::new(&b"new\nwen\n"[..]);
        let err = passwd(&mut transport, &mut passwords, "/a.7z").unwrap_err();
        assert_eq!(err.to_string(), "passwords do not match");
        assert_eq!(transport.sent.len(), 1);
    }
}
