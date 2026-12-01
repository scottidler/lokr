//! The socket server. One request line per connection, one response line back.
//!
//! - The peer uid is checked (`SO_PEERCRED`) before a byte is read; a foreign uid's connection
//!   is closed with its request unread and no reply.
//! - A request line is capped at `MAX_LINE_BYTES` and must arrive within the I/O timeout. It is
//!   read into one zeroed, never-reallocated `Zeroizing` buffer, because an `Unlock` line holds a
//!   password.
//! - Every connection is its own task, and archive work (the KDF of `Unlock`, key probing, `add`,
//!   `checkout`, `checkin`, `merge`, `rm`, `mv`, `ls`, `get`, `lock`, `ready`, `passwd`, and hashing checkouts for `status`) runs
//!   on a blocking worker, so the accept loop and `status` answer during a long operation.
//! - Every `Response::Error` is logged at warn with the request kind and its archive (or
//!   checkout id), never a password: a failed operation leaves a line in the daemon log.

use std::collections::BTreeSet;
use std::future::Future;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eyre::{Result, WrapErr, bail, eyre};
use lokr_core::display::shown;
use lokr_core::engine::{
    self, ArchiveKey, ClashRule, EngineError, ExtractHooks, LockDir, MergeAction, PathHook, PolicyViolation, Publish,
    RekeyHooks, RekeyKeys, SrcOutcome, WriteHooks,
};
use lokr_core::names::is_lokr_internal;
use lokr_ipc::{
    AddPath, AddedEntry, KeptSource, MAX_LINE_BYTES, MemoryLock, OpResult, Request, Response, SavedAs, StatusReport,
    decode_line, encode_line,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use zeroize::Zeroizing;

use crate::checkout::clock::SystemClock;
use crate::checkout::manifest::format_time;
use crate::checkout::{Checkouts, Lookup, SettleMode, Settled};
use crate::custody::{self, KeyResolution, SourceKey, lock_keys};
use crate::destination::check_archive_destination;
use crate::get::{Watched, check_unwatched};
use crate::keystore::KeyStore;
use crate::mv::{self, MoveOperands};
use crate::operation::Operation;
use crate::peer::PeerCredentials;
use crate::remove::{NAME_PREVIEW_BYTES, list_preview, preview};
use crate::seams::AddSeams;
use crate::select::Operands;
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
    rekey_hooks: RekeyHooks,
    checkouts: Arc<Checkouts>,
    watchers: Arc<Watchers>,
    /// What [`crate::harden::lock_memory`] did at startup, reported by `status`.
    memory: MemoryLock,
    /// Runs at the start of each `unlock`, before its checks: a test seam; production has none.
    before_unlock: Option<PathHook>,
}

impl Daemon {
    pub fn new(
        keys: KeyStore,
        own_uid: u32,
        peer: Box<dyn PeerCredentials>,
        io_timeout: Duration,
        runtime_dir: PathBuf,
        memory: MemoryLock,
    ) -> Self {
        let checkouts = Checkouts::new(
            runtime_dir.join(CHECKOUTS_DIR),
            runtime_dir.clone(),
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
            rekey_hooks: RekeyHooks::none(),
            checkouts: Arc::new(checkouts),
            watchers: Arc::new(Watchers::none()),
            memory,
            before_unlock: None,
        }
    }

    /// A hook run at the start of each `unlock` (see [`crate::seams::unlock_seam_for_daemon`]).
    pub fn with_unlock_seam(mut self, hook: Option<PathHook>) -> Self {
        self.before_unlock = hook;
        self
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

    /// Failure-injection seams for `passwd`'s rekey; production keeps [`RekeyHooks::none`].
    pub fn with_rekey_hooks(mut self, hooks: RekeyHooks) -> Self {
        self.rekey_hooks = hooks;
        self
    }

    /// The per-archive write locks' dir under the runtime dir, created when missing.
    fn locks(&self) -> Result<LockDir> {
        crate::instance::prepare_lock_dir(&self.runtime_dir, self.own_uid)
    }
}

/// Accept connections until `shutdown` resolves, and return what it resolved to. Each connection
/// runs on its own task.
pub async fn serve<T>(daemon: Arc<Daemon>, listener: UnixListener, shutdown: impl Future<Output = T>) -> Result<T> {
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            why = &mut shutdown => {
                log::info!("serve: shutting down");
                return Ok(why);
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
    let subject = request_subject(&request);
    let outcome = match request {
        Request::Status => on_worker(daemon, &subject, status).await,
        Request::Unlock { archive, password } => {
            on_worker(daemon, &subject, move |daemon| {
                let identity = custody::identity_of(&archive)?;
                if let Some(hook) = &daemon.before_unlock {
                    hook(&identity)?;
                }
                custody::unlock(&daemon.keys, &identity, &password)?;
                daemon.watchers.flush(&identity)?;
                Ok(Response::Ok {
                    result: OpResult::Unlocked,
                })
            })
            .await
        }
        Request::Add {
            archive,
            paths,
            cwd,
            replace,
        } => {
            on_worker(daemon, &subject, move |daemon| {
                add(daemon, &archive, &paths, &cwd, replace)
            })
            .await
        }
        Request::Checkout { archive, duration } => {
            on_worker(daemon, &subject, move |daemon| {
                checkout(daemon, &archive, duration.as_deref())
            })
            .await
        }
        Request::Checkin { id_or_archive, prune } => {
            on_worker(daemon, &subject, move |daemon| checkin(daemon, &id_or_archive, prune)).await
        }
        Request::Merge { src, dst } => on_worker(daemon, &subject, move |daemon| merge(daemon, &src, &dst)).await,
        Request::Remove { archive, names, glob } => {
            on_worker(daemon, &subject, move |daemon| remove(daemon, &archive, &names, glob)).await
        }
        Request::Move { archive, from, to } => {
            on_worker(daemon, &subject, move |daemon| {
                move_entries(daemon, &archive, &from, &to)
            })
            .await
        }
        Request::List { archive } => on_worker(daemon, &subject, move |daemon| list(daemon, &archive)).await,
        Request::Get { archive, names, dir } => {
            on_worker(daemon, &subject, move |daemon| {
                get(daemon, &archive, &names, Path::new(&dir))
            })
            .await
        }
        Request::Lock { archive, all } => {
            on_worker(daemon, &subject, move |daemon| lock(daemon, archive.as_deref(), all)).await
        }
        Request::Ready { archive } => on_worker(daemon, &subject, move |daemon| ready(daemon, &archive)).await,
        Request::Passwd { archive, new_password } => {
            on_worker(daemon, &subject, move |daemon| passwd(daemon, &archive, &new_password)).await
        }
    };
    outcome.unwrap_or_else(|e| {
        let message = format!("{e:#}");
        log::warn!("{}", error_log_line(&subject, &message));
        Response::Error { message }
    })
}

/// What a request acts on, for its error log line: the kind, and the archive (or checkout id). No
/// request field that can hold a password is ever read here.
pub fn request_subject(request: &Request) -> String {
    match request {
        Request::Unlock { archive, .. } => format!("unlock {archive}"),
        Request::Add { archive, .. } => format!("add {archive}"),
        Request::Checkout { archive, .. } => format!("checkout {archive}"),
        Request::Checkin {
            id_or_archive,
            prune: false,
        } => format!("checkin {id_or_archive}"),
        Request::Checkin {
            id_or_archive,
            prune: true,
        } => format!("checkin --prune {id_or_archive}"),
        Request::Merge { src, dst } => format!("merge {src} into {dst}"),
        Request::Remove { archive, .. } => format!("rm {archive}"),
        Request::Move { archive, .. } => format!("mv {archive}"),
        Request::List { archive } => format!("ls {archive}"),
        Request::Get { archive, .. } => format!("get {archive}"),
        Request::Lock {
            archive: Some(archive), ..
        } => format!("lock {archive}"),
        Request::Lock { archive: None, .. } => "lock --all".to_string(),
        Request::Ready { archive } => format!("ready {archive}"),
        Request::Passwd { archive, .. } => format!("passwd {archive}"),
        Request::Status => "status".to_string(),
    }
}

/// The warn line for a request that ended in `Response::Error`.
pub fn error_log_line(subject: &str, message: &str) -> String {
    format!("{subject} failed: {message}")
}

/// Checkouts are read (and hashed) before the key mutex is taken; each checkout whose archive has
/// no key cached gets the `lokr unlock` fix.
fn status(daemon: &Daemon) -> Result<Response> {
    let mut checkouts = daemon.checkouts.status()?;
    let keys = lock_keys(&daemon.keys)?;
    for checkout in &mut checkouts {
        if !keys.has_key(Path::new(&checkout.archive)) {
            checkout.fix = Some(format!("lokr unlock {}", checkout.archive));
        }
    }
    let unlocked = keys
        .unlocked()
        .into_iter()
        .map(|path| path.display().to_string())
        .collect();
    drop(keys);
    Ok(Response::Ok {
        result: OpResult::Status(StatusReport {
            unlocked,
            checkouts,
            watchers: daemon.watchers.status(),
            memory: daemon.memory,
        }),
    })
}

/// The duration first (a bad `--for` fails before any password is asked for), then the key,
/// then the extract.
fn checkout(daemon: &Daemon, archive: &str, duration: Option<&str>) -> Result<Response> {
    let identity = custody::identity_of(archive)?;
    let duration = daemon.checkouts.duration(duration)?;
    if !identity.is_file() {
        bail!("no archive at {}", shown(&identity));
    }
    let key = match custody::resolve_key(&daemon.keys, &identity)? {
        KeyResolution::Ready(key) => key,
        KeyResolution::NeedPassword { create } => {
            return Ok(Response::NeedPassword {
                archive: identity.display().to_string(),
                create,
                checkout: None,
            });
        }
    };
    let manifest = daemon.checkouts.checkout(&identity, &key, duration)?;
    Ok(Response::Ok {
        result: OpResult::CheckedOut {
            dir: daemon.checkouts.dir_of(&manifest.id).display().to_string(),
            id: manifest.id,
            expires_at: format_time(manifest.expires_at),
        },
    })
}

/// The checkout id `checkin` acts on. An absolute path naming an existing file is an archive: its
/// one checkout, and none or several is an error naming the fix. Anything else is an id.
fn checkin_target(daemon: &Daemon, id_or_archive: &str) -> Result<String> {
    let path = Path::new(id_or_archive);
    if !(path.is_absolute() && path.is_file()) {
        return Ok(id_or_archive.to_string());
    }
    let identity = custody::identity_of(id_or_archive)?;
    let ids = daemon.checkouts.checkin_candidates(&identity)?;
    match ids.as_slice() {
        [id] => {
            log::debug!("checkin_target: {} is checkout {id}", identity.display());
            Ok(id.clone())
        }
        [] => bail!(
            "{} has no checkout; run lokr checkout {} to make one",
            shown(&identity),
            shown(&identity)
        ),
        many => bail!(
            "{} has {} checkouts ({}); check one in by id",
            shown(&identity),
            many.len(),
            many.join(", ")
        ),
    }
}

/// Settle the checkout now, as expiry would; with `prune`, also remove what the checkout lost. The
/// id is resolved first, so a `NeedPassword` names it and the resend carries it (an archive whose
/// checkout an expiry finishes during the unlock would otherwise resolve to no checkout). A key is
/// asked for only when there is something to write back or to prune. A checkout an expiry
/// finished meanwhile is reported as checked in, unless a prune was asked for: that expiry pruned
/// nothing.
fn checkin(daemon: &Daemon, id_or_archive: &str, prune: bool) -> Result<Response> {
    let id = checkin_target(daemon, id_or_archive)?;
    let id = id.as_str();
    if !lokr_ipc::is_checkout_id(id) {
        bail!("malformed checkout id {id:?}");
    }
    let archive = match daemon.checkouts.lookup(id)? {
        Lookup::Live { archive } => archive,
        Lookup::Finished { archive } if !prune => {
            return Ok(checked_in(id, &archive, 0, Vec::new(), &BTreeSet::new(), false, 0));
        }
        Lookup::Finished { .. } => bail!("checkout {id} is already checked in; pruned nothing"),
        Lookup::Unknown => bail!("no checkout {id}"),
    };
    let need_password = |create| Response::NeedPassword {
        archive: archive.display().to_string(),
        create,
        checkout: Some(id.to_string()),
    };
    let key = match custody::resolve_key(&daemon.keys, &archive)? {
        KeyResolution::Ready(key) => Some(key),
        KeyResolution::NeedPassword { create } => {
            if daemon.checkouts.needs_key(id, prune)? {
                return Ok(need_password(create));
            }
            None
        }
    };
    let mode = if prune {
        SettleMode::FinishPruning
    } else {
        SettleMode::Finish
    };
    match daemon.checkouts.settle(id, key.as_ref(), mode)? {
        Settled::CheckedIn {
            written,
            saved_as,
            deleted,
            deleted_unknown,
            pruned,
        } => Ok(checked_in(
            id,
            &archive,
            written,
            saved_as,
            &deleted,
            deleted_unknown,
            pruned,
        )),
        Settled::Gone if !prune => Ok(checked_in(id, &archive, 0, Vec::new(), &BTreeSet::new(), false, 0)),
        Settled::Gone => bail!("checkout {id} is already checked in; pruned nothing"),
        Settled::NoKey { .. } => Ok(need_password(!archive.exists())),
        Settled::Saved { .. } => bail!("checkout {id} was saved, not checked in"),
    }
}

/// The `CheckedIn` reply for checkout `id` of `archive`, its deleted names cut to
/// [`NAME_PREVIEW_BYTES`].
fn checked_in(
    id: &str,
    archive: &Path,
    written: u32,
    saved_as: Vec<SavedAs>,
    deleted: &BTreeSet<String>,
    deleted_unknown: bool,
    pruned: usize,
) -> Response {
    let (deleted, deleted_more) = preview(deleted, NAME_PREVIEW_BYTES);
    Response::Ok {
        result: OpResult::CheckedIn {
            id: id.to_string(),
            archive: archive.display().to_string(),
            written,
            saved_as,
            deleted,
            deleted_more,
            deleted_unknown,
            pruned: u64::try_from(pruned).unwrap_or(u64::MAX),
        },
    }
}

/// Plan first, so a rejected path fails before any password is asked for; then the key; then the
/// write and the source deletes.
fn add(daemon: &Daemon, archive: &str, paths: &[AddPath], cwd: &str, replace: bool) -> Result<Response> {
    let identity = custody::identity_of(archive)?;
    check_archive_destination(&identity, &daemon.runtime_dir)?;
    let plan = add::plan(&identity, paths, cwd, &daemon.runtime_dir)?;
    let key = match custody::resolve_key(&daemon.keys, &identity)? {
        KeyResolution::Ready(key) => key,
        KeyResolution::NeedPassword { create } => {
            return Ok(Response::NeedPassword {
                archive: identity.display().to_string(),
                create,
                checkout: None,
            });
        }
    };
    let clash = if replace {
        ClashRule::Replace
    } else {
        ClashRule::KeepBoth
    };
    let outcome = add::run(&identity, &key, plan, clash, &daemon.locks()?, &daemon.add_seams)?;
    let (listed, more) = add::listed(&outcome.named, NAME_PREVIEW_BYTES);
    let entries = listed
        .into_iter()
        .map(|named| AddedEntry {
            name: named.stored,
            kept_both_of: named.kept_both_of,
        })
        .collect();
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
            entries,
            more,
        },
    })
}

/// Everything that can fail without a key fails first: the same archive twice, a missing
/// archive, a DST whose header is plaintext. Then SRC's key (none for a SRC that needs none), then
/// DST's, so a merge across two passwords asks at most twice. Then the merge itself, with plaintext
/// staged only under the runtime dir: under both archive locks, a live checkout of SRC refuses it
/// (a checkout registers under SRC's lock, so none can start between the check and the delete).
/// SRC deleted is the plain reply; SRC kept is named in `kept`.
fn merge(daemon: &Daemon, src: &str, dst: &str) -> Result<Response> {
    let src = custody::identity_of(src)?;
    let dst = custody::identity_of(dst)?;
    if src == dst {
        bail!("cannot merge {} into itself", shown(&dst));
    }
    check_archive_destination(&dst, &daemon.runtime_dir)?;
    check_archive_destination(&src, &daemon.runtime_dir)?;
    refuse_unmergeable_operand(&src, "SRC")?;
    refuse_unmergeable_operand(&dst, "DST")?;
    if is_lokr_internal(&src) {
        bail!(
            "{} is a lokr temp file or a delete staging file; lokr owns it, so it is not merged",
            shown(&src)
        );
    }
    for archive in [&src, &dst] {
        if !archive.is_file() {
            bail!("no archive at {}", shown(archive));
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
        checkout: None,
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
    let report = engine::merge(
        &src,
        src_key.as_ref(),
        &dst,
        &dst_key,
        &staging,
        &daemon.locks()?,
        &WriteHooks::none(),
        || -> Result<()> {
            let live = daemon.checkouts.live_of(&src)?;
            if !live.is_empty() {
                bail!(
                    "{} has a live checkout ({}); check it in first",
                    shown(&src),
                    live.join(", ")
                );
            }
            Ok(())
        },
    )?;
    if let Some(Publish::PublishedUncertain { error }) = &report.publish {
        bail!(
            "archive written, durability not confirmed: {error}; {} kept",
            shown(&src)
        );
    }
    let kept = match report.src {
        SrcOutcome::Deleted => None,
        SrcOutcome::Kept { left_at, reason } => Some(KeptSource {
            path: src.display().to_string(),
            left_at: left_at.display().to_string(),
            reason,
        }),
        SrcOutcome::Untouched => bail!(
            "merge left {} untouched without a durability error; {} kept",
            shown(&dst),
            shown(&src)
        ),
    };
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
            kept,
        },
    })
}

/// A merge operand that is a symlink (SRC would be unlinked as the link, DST's durability fsync
/// would sync the link's directory) or anything else that is not a regular file is refused. A missing path is left
/// to the `no archive at` check.
fn refuse_unmergeable_operand(path: &Path, role: &str) -> Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).wrap_err_with(|| format!("cannot stat {}", shown(path))),
    };
    if metadata.file_type().is_symlink() {
        bail!(
            "{} ({role}) is a symlink; lokr merges only regular archive files",
            shown(path)
        );
    }
    if !metadata.file_type().is_file() {
        bail!("{} ({role}) is not a regular file", shown(path));
    }
    Ok(())
}

/// Everything that can fail without a key fails first: a bad destination, a refused operand, a
/// missing archive, a plaintext header. Then the key. Then, under the archive lock, the
/// live-checkout check and the operand matching (the selector), then the write. A checkout either
/// registered before the check, or starts after the write published.
fn remove(daemon: &Daemon, archive: &str, names: &[String], glob: bool) -> Result<Response> {
    let identity = custody::identity_of(archive)?;
    check_archive_destination(&identity, &daemon.runtime_dir)?;
    let operands = Operands::parse(names, glob)?.offering_glob();
    if !identity.is_file() {
        bail!("no archive at {}", shown(&identity));
    }
    if !engine::header_is_encrypted(&identity)? {
        bail!("{} has a plaintext header; lokr does not write to it", shown(&identity));
    }
    let key = match custody::resolve_key(&daemon.keys, &identity)? {
        KeyResolution::Ready(key) => key,
        KeyResolution::NeedPassword { create } => {
            return Ok(Response::NeedPassword {
                archive: identity.display().to_string(),
                create,
                checkout: None,
            });
        }
    };
    let select = |entries: &[engine::EntryInfo]| -> Result<BTreeSet<String>> {
        let live = daemon.checkouts.live_of(&identity)?;
        if !live.is_empty() {
            bail!(
                "{} has a live checkout ({}); check it in first",
                shown(&identity),
                live.join(", ")
            );
        }
        Ok(operands.select(&identity, entries)?)
    };
    let report = engine::remove(&identity, &key, select, &daemon.locks()?, &WriteHooks::none())?;
    if let Publish::PublishedUncertain { error } = &report.publish {
        bail!("archive written, durability not confirmed: {error}");
    }
    let (listed, more) = preview(&report.removed, NAME_PREVIEW_BYTES);
    log::info!(
        "remove: {}: removed {} ({} decoded, {} raw-copied, {} dropped blocks)",
        identity.display(),
        report.removed.len(),
        report.source_blocks_decoded,
        report.raw_copied_blocks,
        report.dropped_blocks
    );
    Ok(Response::Ok {
        result: OpResult::Removed {
            removed: u64::try_from(report.removed.len()).unwrap_or(u64::MAX),
            names: listed,
            more,
        },
    })
}

/// `mv` in `rm`'s shape: everything that can fail without a key fails first (a bad destination, a
/// refused operand, a missing archive, a plaintext header), then the key. Then, under the archive
/// lock, the live-checkout check and the plan, then the write, which renames without a decode.
fn move_entries(daemon: &Daemon, archive: &str, from: &[String], to: &str) -> Result<Response> {
    let identity = custody::identity_of(archive)?;
    check_archive_destination(&identity, &daemon.runtime_dir)?;
    if from.is_empty() {
        bail!("mv needs at least one entry to move");
    }
    let operands = MoveOperands::parse(from, to)?;
    if !identity.is_file() {
        bail!("no archive at {}", shown(&identity));
    }
    if !engine::header_is_encrypted(&identity)? {
        bail!("{} has a plaintext header; lokr does not write to it", shown(&identity));
    }
    let key = match custody::resolve_key(&daemon.keys, &identity)? {
        KeyResolution::Ready(key) => key,
        KeyResolution::NeedPassword { create } => {
            return Ok(Response::NeedPassword {
                archive: identity.display().to_string(),
                create,
                checkout: None,
            });
        }
    };
    let plan = |entries: &[engine::EntryInfo]| -> Result<engine::RenamePlan> {
        let live = daemon.checkouts.live_of(&identity)?;
        if !live.is_empty() {
            bail!(
                "{} has a live checkout ({}); check it in first",
                shown(&identity),
                live.join(", ")
            );
        }
        Ok(operands.plan(&identity, entries)?)
    };
    let report = engine::rename(&identity, &key, plan, &daemon.locks()?, &WriteHooks::none())?;
    if let Publish::PublishedUncertain { error } = &report.publish {
        bail!("archive written, durability not confirmed: {error}");
    }
    log::info!(
        "move: {}: renamed {}, created {} dirs ({} decoded, {} raw-copied blocks)",
        identity.display(),
        report.renamed.len(),
        report.dirs.len(),
        report.source_blocks_decoded,
        report.raw_copied_blocks
    );
    let (entries, more) = mv::preview(&report.renamed, NAME_PREVIEW_BYTES)?;
    Ok(Response::Ok {
        result: OpResult::Moved {
            moved: u64::try_from(report.renamed.len()).unwrap_or(u64::MAX),
            entries,
            more,
        },
    })
}

/// A read of an archive with a plaintext header is refused before the key, as `rm` refuses a write:
/// the archive policy refuses it once opened, so asking for a password first would only prompt
/// for an archive that is then refused. The error is the policy's own.
fn refuse_plaintext_header(identity: &Path) -> Result<()> {
    if !engine::header_is_encrypted(identity)? {
        return Err(engine::EngineError::Policy {
            archive: identity.to_path_buf(),
            violation: engine::PolicyViolation::HeaderNotEncrypted,
        }
        .into());
    }
    Ok(())
}

/// `ls`: the same checks as `rm` up to the key, then the header inventory. No archive lock and no
/// block decode: `open_accepted` reads the header through one open fd, so a concurrent publish
/// (a rename) leaves this read on the archive it opened.
fn list(daemon: &Daemon, archive: &str) -> Result<Response> {
    let identity = custody::identity_of(archive)?;
    check_archive_destination(&identity, &daemon.runtime_dir)?;
    if !identity.is_file() {
        bail!("no archive at {}", shown(&identity));
    }
    refuse_plaintext_header(&identity)?;
    let key = match custody::resolve_key(&daemon.keys, &identity)? {
        KeyResolution::Ready(key) => key,
        KeyResolution::NeedPassword { create } => {
            return Ok(Response::NeedPassword {
                archive: identity.display().to_string(),
                create,
                checkout: None,
            });
        }
    };
    let entries = engine::open_accepted(&identity, &key)?.entries();
    let (listed, more) = list_preview(&entries, NAME_PREVIEW_BYTES)?;
    log::info!(
        "list: {}: {} entries, {} listed",
        identity.display(),
        entries.len(),
        listed.len()
    );
    Ok(Response::Ok {
        result: OpResult::Listed { entries: listed, more },
    })
}

/// `get`: everything that can fail without a key fails first (a refused operand, an output dir
/// that is not an absolute directory, a missing archive, a plaintext header), then the key. Then the engine opens the
/// archive, the operands place their subtrees in the `cp -r` layout (an operand matching nothing
/// names the closest entry; two operands with one last segment are refused), a target in a watched
/// folder is refused, every target is checked, and only then is anything written. No
/// archive lock: the archive is read through one open fd, as checkout's extract reads it.
fn get(daemon: &Daemon, archive: &str, names: &[String], dir: &Path) -> Result<Response> {
    let identity = custody::identity_of(archive)?;
    check_archive_destination(&identity, &daemon.runtime_dir)?;
    let operands = Operands::parse(names, false)?;
    if !dir.is_absolute() {
        bail!("output directory {} is not absolute", shown(dir));
    }
    if !dir.is_dir() {
        bail!("output directory {} is not a directory", shown(dir));
    }
    if !identity.is_file() {
        bail!("no archive at {}", shown(&identity));
    }
    refuse_plaintext_header(&identity)?;
    let key = match custody::resolve_key(&daemon.keys, &identity)? {
        KeyResolution::Ready(key) => key,
        KeyResolution::NeedPassword { create } => {
            return Ok(Response::NeedPassword {
                archive: identity.display().to_string(),
                create,
                checkout: None,
            });
        }
    };
    let watched = Watched::of(&daemon.watchers.specs());
    let select = |entries: &[engine::EntryInfo]| -> Result<Vec<engine::Placement>> {
        let placed = operands.place(&identity, dir, entries)?;
        check_unwatched(dir, placed.iter().map(|p| p.target.as_str()), &watched)?;
        Ok(placed)
    };
    let report = engine::get(&identity, &key, dir, select, &ExtractHooks::none())?;
    log::info!(
        "get: {}: wrote {} files and {} dirs into {} ({} of {} blocks decoded)",
        identity.display(),
        report.files,
        report.dirs,
        dir.display(),
        report.blocks_decoded,
        report.blocks
    );
    let (listed, more) = preview(&report.written, NAME_PREVIEW_BYTES);
    Ok(Response::Ok {
        result: OpResult::Got {
            dir: dir.display().to_string(),
            written: u64::try_from(report.written.len()).unwrap_or(u64::MAX),
            names: listed,
            more,
        },
    })
}

/// `lock <archive>` drops that archive's key, if any, and marks its identity locked, so no
/// sibling's key re-opens it by probing until an unlock. `lock --all` drops every key and marks
/// each dropped identity. Archives sharing a password keep their keys. A watcher or checkout of a
/// locked archive finds no key from then on, as after a restart.
fn lock(daemon: &Daemon, archive: Option<&str>, all: bool) -> Result<Response> {
    let locked = match (archive, all) {
        (Some(archive), false) => {
            let identity = custody::identity_of(archive)?;
            let dropped = lock_keys(&daemon.keys)?.lock(&identity);
            log::info!("lock: {} locked (a key was cached: {dropped})", identity.display());
            vec![identity]
        }
        (None, true) => {
            let dropped = lock_keys(&daemon.keys)?.lock_all();
            log::info!("lock: all: dropped {} keys", dropped.len());
            dropped
        }
        _ => bail!("lock takes an archive or --all, not both and not neither"),
    };
    Ok(Response::Ok {
        result: OpResult::Locked {
            archives: locked.iter().map(|path| path.display().to_string()).collect(),
        },
    })
}

/// The checks `passwd` makes before any key: a bad destination, a missing archive, a plaintext
/// header.
fn check_rekeyable(daemon: &Daemon, identity: &Path) -> Result<()> {
    check_archive_destination(identity, &daemon.runtime_dir)?;
    if !identity.is_file() {
        bail!("no archive at {}", shown(identity));
    }
    refuse_plaintext_header(identity)
}

/// `ready`: `passwd`'s first request. The same checks as `passwd` itself, then the key: cached,
/// probed, or asked for, so the current password is asked for before the new one.
fn ready(daemon: &Daemon, archive: &str) -> Result<Response> {
    let identity = custody::identity_of(archive)?;
    check_rekeyable(daemon, &identity)?;
    match custody::resolve_key(&daemon.keys, &identity)? {
        KeyResolution::Ready(_) => Ok(Response::Ok {
            result: OpResult::Ready,
        }),
        KeyResolution::NeedPassword { create } => Ok(Response::NeedPassword {
            archive: identity.display().to_string(),
            create,
            checkout: None,
        }),
    }
}

/// `passwd`: everything that can fail without a key fails first, then the key, which the client's
/// `ready` resolved; `NeedPassword` here means a `lock` dropped it since, and the client stops.
/// Then, under the archive lock: the live-checkout refusal, the free-space check, the rekey with
/// plaintext staged only under the runtime dir, and, once published, this archive's key replaced
/// by the new one. Archives that shared the old password keep it. A failed publish leaves the old
/// archive and its old key.
fn passwd(daemon: &Daemon, archive: &str, new_password: &str) -> Result<Response> {
    let identity = custody::identity_of(archive)?;
    let generation = lock_keys(&daemon.keys)?.generation();
    check_rekeyable(daemon, &identity)?;
    let new_key = ArchiveKey::new(new_password)?;
    let old_key = match custody::resolve_key(&daemon.keys, &identity)? {
        KeyResolution::Ready(key) => key,
        KeyResolution::NeedPassword { create } => {
            log::info!("passwd: {} has no key now; a lock ran after ready", identity.display());
            return Ok(Response::NeedPassword {
                archive: identity.display().to_string(),
                create,
                checkout: None,
            });
        }
    };
    let staging = merge::prepare_staging(&daemon.runtime_dir, daemon.own_uid)?;
    let guard = || -> Result<()> {
        let live = daemon.checkouts.live_of(&identity)?;
        if !live.is_empty() {
            bail!(
                "{} has a live checkout ({}); check it in first",
                shown(&identity),
                live.join(", ")
            );
        }
        Ok(())
    };
    let published =
        |publish: &Publish| -> Result<()> { cache_new_key(daemon, &identity, new_password, generation, publish) };
    let report = engine::rekey(
        &identity,
        RekeyKeys {
            old: &old_key,
            new: &new_key,
        },
        &staging,
        &daemon.locks()?,
        &daemon.rekey_hooks,
        guard,
        published,
    )?;
    log::info!(
        "passwd: {}: re-encrypted {} files in {} blocks ({} bytes staged)",
        identity.display(),
        report.files,
        report.blocks,
        report.staged_bytes
    );
    Ok(Response::Ok {
        result: OpResult::Rekeyed,
    })
}

/// After `passwd`'s publish, under the archive lock: the new key replaces this archive's key, and
/// only this archive's. A publish whose durability is not confirmed caches neither key, since
/// either archive may be the one on disk after a crash. A lock of any kind that ran since `passwd`
/// began stands: the new key is not cached when the lock `generation` moved, as an unlock refuses
/// (a `lock --all` or a screen lock marks only the keys it found, and this archive's may have
/// idled out mid-rekey). Whatever the outcome, the identity's key version moves first
/// ([`KeyStore::rekeyed`]), so an unlock or a probe that checked a password against the old
/// archive does not cache it.
fn cache_new_key(
    daemon: &Daemon,
    identity: &Path,
    new_password: &str,
    generation: u64,
    publish: &Publish,
) -> Result<()> {
    let mut store = lock_keys(&daemon.keys)?;
    store.rekeyed(identity);
    match publish {
        Publish::Published if store.is_locked(identity) || store.generation() != generation => {
            log::info!(
                "passwd: a lock ran during the rekey of {} (generation {generation} -> {}); its new key is not cached",
                identity.display(),
                store.generation()
            );
            Ok(())
        }
        Publish::Published => {
            if let Err(e) = store.insert(identity.to_path_buf(), new_password) {
                store.remove(identity);
                return Err(e.wrap_err(format!(
                    "changed the password of {}, but its new key is not cached; run lokr unlock {}",
                    shown(identity),
                    shown(identity)
                )));
            }
            Ok(())
        }
        Publish::PublishedUncertain { error } => {
            store.remove(identity);
            bail!(
                "archive written, durability not confirmed: {error}; the key for {} was dropped, so run lokr unlock {} with the password that opens it",
                shown(identity),
                shown(identity)
            )
        }
    }
}

/// Run blocking archive work off the accept loop and the connection's task.
/// The work runs as one [`Operation`] named `subject`.
async fn on_worker(
    daemon: &Arc<Daemon>,
    subject: &str,
    work: impl FnOnce(&Daemon) -> Result<Response> + Send + 'static,
) -> Result<Response> {
    let daemon = Arc::clone(daemon);
    let label = format!("request {subject}");
    tokio::task::spawn_blocking(move || Operation::run(label, || work(&daemon)))
        .await
        .map_err(|e| eyre!("worker failed: {e}"))?
}

#[cfg(test)]
mod tests;
