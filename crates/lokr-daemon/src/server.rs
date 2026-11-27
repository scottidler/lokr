//! The socket server. One request line per connection, one response line back.
//!
//! - The peer uid is checked (`SO_PEERCRED`) before a byte is read; a foreign uid's connection
//!   is closed with its request unread and no reply.
//! - A request line is capped at `MAX_LINE_BYTES` and must arrive within the I/O timeout. It is
//!   read into one zeroed, never-reallocated `Zeroizing` buffer, because an `Unlock` line holds a
//!   password.
//! - Every connection is its own task, and archive work (the KDF of `Unlock`, key probing, `add`,
//!   `checkout`, `checkin`, `merge`, and hashing checkouts for `status`) runs on a blocking worker, so the
//!   accept loop and `status` answer during a long operation.

use std::future::Future;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eyre::{Result, bail, eyre};
use lokr_core::engine::{self, EngineError, MergeAction, PolicyViolation, Publish, WriteHooks};
use lokr_ipc::{
    AddPath, KeptSource, MAX_LINE_BYTES, OpResult, Request, Response, SavedAs, StatusReport, decode_line, encode_line,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use zeroize::Zeroizing;

use crate::checkout::clock::SystemClock;
use crate::checkout::manifest::{format_time, is_valid_id};
use crate::checkout::{Checkouts, Lookup, SettleMode, Settled};
use crate::custody::{self, KeyResolution, SourceKey, lock_keys};
use crate::destination::check_archive_destination;
use crate::keystore::KeyStore;
use crate::peer::PeerCredentials;
use crate::seams::AddSeams;
use crate::watch::Watchers;
use crate::{add, merge};

/// Pause after a failed `accept` (for example EMFILE), so the loop does not spin.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// A checkout's default lifetime when no config sets one.
const DEFAULT_CHECKOUT_DURATION: Duration = Duration::from_secs(3600);

/// The checkouts dir inside lokr's runtime dir.
pub const CHECKOUTS_DIR: &str = "checkouts";

pub struct Daemon {
    keys: Arc<Mutex<KeyStore>>,
    own_uid: u32,
    peer: Box<dyn PeerCredentials>,
    io_timeout: Duration,
    /// lokr's runtime dir, canonicalized: `add` refuses anything under it.
    runtime_dir: PathBuf,
    add_seams: AddSeams,
    checkouts: Arc<Checkouts>,
    watchers: Arc<Watchers>,
}

impl Daemon {
    pub fn new(
        keys: KeyStore,
        own_uid: u32,
        peer: Box<dyn PeerCredentials>,
        io_timeout: Duration,
        runtime_dir: PathBuf,
    ) -> Self {
        let checkouts = Checkouts::new(
            runtime_dir.join(CHECKOUTS_DIR),
            own_uid,
            Arc::new(SystemClock),
            DEFAULT_CHECKOUT_DURATION,
        );
        Self {
            keys: Arc::new(Mutex::new(keys)),
            own_uid,
            peer,
            io_timeout,
            runtime_dir,
            add_seams: AddSeams::none(),
            checkouts: Arc::new(checkouts),
            watchers: Arc::new(Watchers::none()),
        }
    }

    pub fn with_watchers(mut self, watchers: Watchers) -> Self {
        self.watchers = Arc::new(watchers);
        self
    }

    pub fn watchers(&self) -> &Arc<Watchers> {
        &self.watchers
    }

    pub fn with_checkouts(mut self, checkouts: Checkouts) -> Self {
        self.checkouts = Arc::new(checkouts);
        self
    }

    pub fn checkouts(&self) -> &Arc<Checkouts> {
        &self.checkouts
    }

    pub fn keys(&self) -> &Arc<Mutex<KeyStore>> {
        &self.keys
    }

    pub fn with_add_seams(mut self, seams: AddSeams) -> Self {
        self.add_seams = seams;
        self
    }
}

/// Accept connections until `shutdown` resolves. Each connection runs on its own task.
pub async fn serve(daemon: Arc<Daemon>, listener: UnixListener, shutdown: impl Future<Output = ()>) -> Result<()> {
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => {
                log::info!("serve: shutting down");
                return Ok(());
            }
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    tokio::spawn(serve_connection(Arc::clone(&daemon), stream));
                }
                Err(e) => {
                    log::error!("serve: accept failed: {e}");
                    tokio::time::sleep(ACCEPT_BACKOFF).await;
                }
            }
        }
    }
}

/// Check the peer, read one request, answer it, close.
pub async fn serve_connection(daemon: Arc<Daemon>, mut stream: UnixStream) {
    let response = match daemon.peer.peer_uid(stream.as_fd()) {
        Err(e) => {
            log::warn!("serve_connection: cannot read peer credentials, dropping: {e}");
            return;
        }
        Ok(uid) if uid != daemon.own_uid => {
            log::warn!(
                "serve_connection: refusing peer uid {uid} (daemon uid {}): closed unread",
                daemon.own_uid
            );
            return;
        }
        Ok(_) => match read_request(&mut stream, daemon.io_timeout).await {
            Ok(request) => handle(&daemon, request).await,
            Err(e) => {
                log::warn!("serve_connection: bad request: {e:#}");
                Response::Error {
                    message: format!("{e:#}"),
                }
            }
        },
    };
    log::debug!("serve_connection: response: {response:?}");
    if let Err(e) = write_response(&mut stream, &response, daemon.io_timeout).await {
        log::warn!("serve_connection: cannot write response: {e:#}");
    }
}

/// The log line for a received request. `Request`'s `Debug` redacts the `Unlock` password; this
/// is the only place a request is formatted for the log.
pub fn request_log_line(request: &Request) -> String {
    format!("request: {request:?}")
}

async fn read_request(stream: &mut UnixStream, timeout: Duration) -> Result<Request> {
    let mut buf = Zeroizing::new(vec![0u8; MAX_LINE_BYTES + 1]);
    let read = async {
        let mut filled = 0;
        loop {
            if filled == buf.len() {
                return Err(eyre!("request line exceeds the {MAX_LINE_BYTES} byte limit"));
            }
            let n = stream.read(&mut buf[filled..]).await?;
            if n == 0 {
                return Err(eyre!("connection closed before a full request line"));
            }
            if let Some(pos) = buf[filled..filled + n].iter().position(|b| *b == b'\n') {
                return Ok(filled + pos);
            }
            filled += n;
        }
    };
    let len = tokio::time::timeout(timeout, read)
        .await
        .map_err(|_| eyre!("no request line within {timeout:?}"))??;
    let text = std::str::from_utf8(&buf[..len]).map_err(|_| eyre!("request line is not UTF-8"))?;
    Ok(decode_line::<Request>(text)?)
}

async fn write_response(stream: &mut UnixStream, response: &Response, timeout: Duration) -> Result<()> {
    let line = encode_line(response)?;
    tokio::time::timeout(timeout, async {
        stream.write_all(line.as_bytes()).await?;
        stream.shutdown().await
    })
    .await
    .map_err(|_| eyre!("response not written within {timeout:?}"))??;
    Ok(())
}

async fn handle(daemon: &Arc<Daemon>, request: Request) -> Response {
    log::debug!("{}", request_log_line(&request));
    let outcome = match request {
        Request::Status => on_worker(daemon, status).await,
        Request::Unlock { archive, password } => {
            on_worker(daemon, move |daemon| {
                let identity = custody::identity_of(&archive)?;
                custody::unlock(&daemon.keys, &identity, &password)?;
                daemon.checkouts.retry_waiting()?;
                daemon.watchers.flush(&identity)?;
                Ok(Response::Ok {
                    result: OpResult::Unlocked,
                })
            })
            .await
        }
        Request::Add { archive, paths, cwd } => {
            on_worker(daemon, move |daemon| add(daemon, &archive, &paths, &cwd)).await
        }
        Request::Checkout { archive, duration } => {
            on_worker(daemon, move |daemon| checkout(daemon, &archive, duration.as_deref())).await
        }
        Request::Checkin { id } => on_worker(daemon, move |daemon| checkin(daemon, &id)).await,
        Request::Merge { src, dst } => on_worker(daemon, move |daemon| merge(daemon, &src, &dst)).await,
    };
    outcome.unwrap_or_else(|e| Response::Error {
        message: format!("{e:#}"),
    })
}

fn status(daemon: &Daemon) -> Result<Response> {
    let unlocked = lock_keys(&daemon.keys)?
        .unlocked()
        .into_iter()
        .map(|path| path.display().to_string())
        .collect();
    Ok(Response::Ok {
        result: OpResult::Status(StatusReport {
            unlocked,
            checkouts: daemon.checkouts.status()?,
            watchers: daemon.watchers.status(),
        }),
    })
}

/// The duration first (a bad `--for` fails before any password is asked for), then the key,
/// then the extract.
fn checkout(daemon: &Daemon, archive: &str, duration: Option<&str>) -> Result<Response> {
    let identity = custody::identity_of(archive)?;
    let duration = daemon.checkouts.duration(duration)?;
    if !identity.is_file() {
        bail!("no archive at {}", identity.display());
    }
    let key = match custody::resolve_key(&daemon.keys, &identity)? {
        KeyResolution::Ready(key) => key,
        KeyResolution::NeedPassword { create } => {
            return Ok(Response::NeedPassword {
                archive: identity.display().to_string(),
                create,
            });
        }
    };
    let manifest = daemon.checkouts.create(&identity, &key, duration)?;
    Ok(Response::Ok {
        result: OpResult::CheckedOut {
            dir: daemon.checkouts.dir_of(&manifest.id).display().to_string(),
            id: manifest.id,
            expires_at: format_time(manifest.expires_at),
        },
    })
}

/// Settle the checkout now, as expiry would. A key is asked for only when there is something to
/// write back. A checkout an expiry finished meanwhile is reported as checked in.
fn checkin(daemon: &Daemon, id: &str) -> Result<Response> {
    if !is_valid_id(id) {
        bail!("malformed checkout id {id:?}");
    }
    let checked_in = |written, saved_as| Response::Ok {
        result: OpResult::CheckedIn {
            id: id.to_string(),
            written,
            saved_as,
        },
    };
    let archive = match daemon.checkouts.lookup(id)? {
        Lookup::Live { archive } => archive,
        Lookup::Finished => return Ok(checked_in(0, Vec::new())),
        Lookup::Unknown => bail!("no checkout {id}"),
    };
    let key = match custody::resolve_key(&daemon.keys, &archive)? {
        KeyResolution::Ready(key) => Some(key),
        KeyResolution::NeedPassword { create } => {
            if daemon.checkouts.has_unsaved(id)? {
                return Ok(Response::NeedPassword {
                    archive: archive.display().to_string(),
                    create,
                });
            }
            None
        }
    };
    match daemon.checkouts.settle(id, key.as_ref(), SettleMode::Finish)? {
        Settled::CheckedIn { written, saved_as } => Ok(checked_in(written, saved_as)),
        Settled::Gone => Ok(checked_in(0, Vec::new())),
        Settled::WaitingForKey { .. } => Ok(Response::NeedPassword {
            archive: archive.display().to_string(),
            create: !archive.exists(),
        }),
        Settled::Saved { .. } => bail!("checkout {id} was saved, not checked in"),
    }
}

/// Plan first, so a rejected path fails before any password is asked for; then the key; then the
/// write and the source deletes.
fn add(daemon: &Daemon, archive: &str, paths: &[AddPath], cwd: &str) -> Result<Response> {
    let identity = custody::identity_of(archive)?;
    check_archive_destination(&identity, &daemon.runtime_dir)?;
    let plan = add::plan(&identity, paths, cwd, &daemon.runtime_dir)?;
    let key = match custody::resolve_key(&daemon.keys, &identity)? {
        KeyResolution::Ready(key) => key,
        KeyResolution::NeedPassword { create } => {
            return Ok(Response::NeedPassword {
                archive: identity.display().to_string(),
                create,
            });
        }
    };
    let outcome = add::run(&identity, &key, plan, &daemon.add_seams)?;
    let kept = outcome
        .kept
        .into_iter()
        .map(|kept| KeptSource {
            path: kept.path.display().to_string(),
            left_at: kept.left_at.display().to_string(),
            reason: kept.reason,
        })
        .collect();
    Ok(Response::Ok {
        result: OpResult::Added {
            added: outcome.added,
            replaced: outcome.replaced,
            unchanged: outcome.unchanged,
            kept,
        },
    })
}

/// Everything that can fail without a key fails first: the same archive twice, a missing
/// archive, a DST whose header is plaintext. Then SRC's key (none for a SRC that needs none), then
/// DST's, so a merge across two passwords asks at most twice. Then the merge itself, with plaintext
/// staged only under the runtime dir.
fn merge(daemon: &Daemon, src: &str, dst: &str) -> Result<Response> {
    let src = custody::identity_of(src)?;
    let dst = custody::identity_of(dst)?;
    if src == dst {
        bail!("cannot merge {} into itself", dst.display());
    }
    check_archive_destination(&dst, &daemon.runtime_dir)?;
    for archive in [&src, &dst] {
        if !archive.is_file() {
            bail!("no archive at {}", archive.display());
        }
    }
    if !engine::header_is_encrypted(&dst)? {
        return Err(EngineError::Policy {
            archive: dst,
            violation: PolicyViolation::HeaderNotEncrypted,
        }
        .into());
    }
    let need_password = |archive: &PathBuf| Response::NeedPassword {
        archive: archive.display().to_string(),
        create: false,
    };
    let src_key = match custody::resolve_source_key(&daemon.keys, &src)? {
        SourceKey::Ready(key) => Some(key),
        SourceKey::NotNeeded => None,
        SourceKey::NeedPassword => return Ok(need_password(&src)),
    };
    let dst_key = match custody::resolve_key(&daemon.keys, &dst)? {
        KeyResolution::Ready(key) => key,
        KeyResolution::NeedPassword { .. } => return Ok(need_password(&dst)),
    };
    let staging = merge::prepare_staging(&daemon.runtime_dir, daemon.own_uid)?;
    let report = engine::merge(&src, src_key.as_ref(), &dst, &dst_key, &staging, &WriteHooks::none())?;
    if let Some(Publish::PublishedUncertain { error }) = &report.publish {
        bail!("archive written, durability not confirmed: {error}");
    }
    let (mut added, mut deduped) = (0, 0);
    let mut saved_as = Vec::new();
    for item in report.items {
        match item.action {
            MergeAction::Added => added += 1,
            MergeAction::Deduped { .. } => deduped += 1,
            MergeAction::Renamed { saved_as: name } => saved_as.push(SavedAs {
                name: item.name,
                saved_as: name,
            }),
        }
    }
    log::info!(
        "merge: {} into {}: added {added}, renamed {}, deduped {deduped}",
        src.display(),
        dst.display(),
        saved_as.len()
    );
    Ok(Response::Ok {
        result: OpResult::Merged {
            added,
            deduped,
            renamed: saved_as,
        },
    })
}

/// Run blocking archive work off the accept loop and the connection's task.
async fn on_worker(
    daemon: &Arc<Daemon>,
    work: impl FnOnce(&Daemon) -> Result<Response> + Send + 'static,
) -> Result<Response> {
    let daemon = Arc::clone(daemon);
    tokio::task::spawn_blocking(move || work(&daemon))
        .await
        .map_err(|e| eyre!("worker failed: {e}"))?
}

#[cfg(test)]
mod tests;
