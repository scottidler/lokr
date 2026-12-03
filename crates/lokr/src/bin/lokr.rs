#![deny(clippy::unwrap_used)]

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use eyre::{Context, Result, bail};
use lokr::client::{self, SocketTransport, Transport};
use lokr::help;
use lokr::output::{self, Format, MemoryView};
use lokr::password::{PasswordSource, StdinPasswords, TtyPasswords};
use lokr::service;
use lokr_core::Config;
use lokr_core::display::shown;
use lokr_core::identity::archive_identity;
use lokr_ipc::{CheckoutInfo, OpResult, Request, Response, StatusReport, WatchState, WatcherInfo};
use serde::Serialize;

#[derive(Parser)]
#[command(
    name = "lokr",
    about = "An encrypted 7z locker: add, check out, merge, and watch AES-256 archives",
    version = env!("BUILD_VERSION"),
    after_help = "Logs are written to: ~/.local/share/lokr/logs/lokr.log",
)]
struct Cli {
    /// Path to config file
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    /// Read passwords from stdin, one line per prompt, instead of the tty
    #[arg(long)]
    password_stdin: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Move files into an archive and delete the sources after verification
    #[command(long_about = help::ADD_LONG, after_long_help = help::ADD_EXAMPLES)]
    Add {
        archive: PathBuf,
        /// Paths or quoted globs; a file is stored as its file name, a directory as its own name
        /// and the paths under it
        #[arg(required = true)]
        paths: Vec<String>,
        /// Replace an entry of the same name that holds different bytes, instead of keeping both
        /// (the new one as <stem>.lokr-<hash><.ext>)
        #[arg(long)]
        replace: bool,
    },
    /// Decrypt an archive to tmpfs until it expires; prints the checkout dir
    #[command(long_about = help::CHECKOUT_LONG, after_long_help = help::CHECKOUT_EXAMPLES)]
    Checkout {
        archive: PathBuf,
        /// How long the checkout lives (humantime, e.g. 30m); default from config
        #[arg(long = "for", value_name = "DURATION")]
        duration: Option<String>,
    },
    /// Write back and remove a checkout now, as expiry would
    ///
    /// Files deleted in the checkout stay in the archive and are listed, with the lokr rm line
    /// that removes them. With --prune they are removed in the same write instead.
    #[command(long_about = help::CHECKIN_LONG, after_long_help = help::CHECKIN_EXAMPLES)]
    Checkin {
        /// A checkout id, or the archive whose one checkout to check in (an existing file is an
        /// archive)
        #[arg(value_name = "ID|ARCHIVE")]
        id_or_archive: String,
        /// Also remove from the archive the files deleted in the checkout (a deleted directory
        /// takes its subtree). Refused, writing nothing, if the archive changed since the
        /// checkout or lokr itself removed files from it
        #[arg(long)]
        prune: bool,
    },
    /// Dedupe-merge each SRC into DST, in order, deleting each SRC once DST holds it
    #[command(long_about = help::MERGE_LONG, after_long_help = help::MERGE_EXAMPLES)]
    Merge {
        dst: PathBuf,
        #[arg(required = true, value_name = "SRC")]
        srcs: Vec<PathBuf>,
    },
    /// Remove entries from an archive; a directory takes its subtree
    #[command(long_about = help::RM_LONG, after_long_help = help::RM_EXAMPLES)]
    Rm {
        archive: PathBuf,
        /// Entry names, taken literally; with --glob, glob patterns
        #[arg(required = true, value_name = "NAME|PATTERN")]
        names: Vec<String>,
        /// Treat every operand as a glob pattern (`*` and `?` stay within one path segment, `**`
        /// spans segments; a hidden segment needs a literal `.`)
        #[arg(long)]
        glob: bool,
    },
    /// Rename or move entries inside an archive, as mv does; no block is decoded
    #[command(long_about = help::MV_LONG, after_long_help = help::MV_EXAMPLES)]
    Mv {
        archive: PathBuf,
        /// Entry names or directory paths, taken literally, as `lokr ls` prints them; a directory
        /// takes its subtree
        #[arg(required = true, value_name = "FROM")]
        from: Vec<String>,
        /// The new name, or a directory to move into: a trailing / or an existing directory moves
        /// each FROM into it under its last segment
        #[arg(value_name = "TO")]
        to: String,
    },
    /// Hand the daemon the password for an archive without doing an operation
    #[command(long_about = help::UNLOCK_LONG, after_long_help = help::UNLOCK_EXAMPLES)]
    Unlock { archive: PathBuf },
    /// Change an archive's password: every block is re-encrypted under the new one, staged on
    /// tmpfs; asks for the current password (when no key is cached), then the new one twice
    #[command(long_about = help::PASSWD_LONG, after_long_help = help::PASSWD_EXAMPLES)]
    Passwd { archive: PathBuf },
    /// Drop an archive's cached key now; it needs `lokr unlock` again, even when another archive
    /// shares its password
    #[command(
        group = clap::ArgGroup::new("target").required(true).args(["archive", "all"]),
        long_about = help::LOCK_LONG,
        after_long_help = help::LOCK_EXAMPLES
    )]
    Lock {
        archive: Option<PathBuf>,
        /// Drop every cached key
        #[arg(long)]
        all: bool,
    },
    /// List an archive's entries: name, kind and size
    #[command(long_about = help::LS_LONG, after_long_help = help::LS_EXAMPLES)]
    Ls {
        archive: PathBuf,
        /// yaml on a tty, json when piped
        #[arg(long, value_enum, ignore_case = true)]
        format: Option<Format>,
    },
    /// Write entries out of an archive into a directory; never overwrites a file
    #[command(long_about = help::GET_LONG, after_long_help = help::GET_EXAMPLES)]
    Get {
        archive: PathBuf,
        /// Entry names, taken literally, as `lokr ls` prints them; a directory takes its subtree.
        /// Each lands under its last segment, as `cp -r` does: trip/x.jpg writes <DIR>/x.jpg
        #[arg(required = true, value_name = "NAME")]
        names: Vec<String>,
        /// The directory to write into (default: the current directory)
        #[arg(short = 'o', long = "output", value_name = "DIR")]
        output: Option<PathBuf>,
    },
    /// Show unlocked archives, checkouts and watchers
    #[command(long_about = help::STATUS_LONG, after_long_help = help::STATUS_EXAMPLES)]
    Status {
        /// yaml on a tty, json when piped
        #[arg(long, value_enum, ignore_case = true)]
        format: Option<Format>,
    },
    /// Manage the lokr-daemon systemd user unit
    #[command(long_about = help::DAEMON_LONG, after_long_help = help::DAEMON_EXAMPLES)]
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
}

#[derive(Subcommand)]
enum DaemonAction {
    /// Write the unit for the lokr-daemon beside this lokr, then enable and start it
    Install,
    /// Disable and stop the unit, then remove it
    Uninstall,
    /// Start the installed unit
    Start,
    /// Stop the installed unit; the daemon's cached keys are dropped
    Stop,
    /// Restart the installed unit, to pick up a config change; cached keys are dropped
    Restart,
    /// Show the unit state and whether the daemon's socket answers
    Status,
}

impl Command {
    fn name(&self) -> &'static str {
        match self {
            Command::Add { .. } => "add",
            Command::Checkout { .. } => "checkout",
            Command::Checkin { .. } => "checkin",
            Command::Merge { .. } => "merge",
            Command::Rm { .. } => "rm",
            Command::Mv { .. } => "mv",
            Command::Unlock { .. } => "unlock",
            Command::Passwd { .. } => "passwd",
            Command::Lock { .. } => "lock",
            Command::Ls { .. } => "ls",
            Command::Get { .. } => "get",
            Command::Status { .. } => "status",
            Command::Daemon { .. } => "daemon",
        }
    }
}

/// stderr gets the one-line `Error: {err:#}` chain; the log file gets the full `{err:?}` report.
/// Returning the report from `main` would print eyre's `Location:` block instead.
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            log::error!("{err:?}");
            eprintln!("Error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    lokr_core::logging::init("lokr.log").context("Failed to setup logging")?;
    let config = Config::load(cli.config.as_ref()).context("Failed to load configuration")?;
    log::debug!(
        "dispatch: command={} password_stdin={} watch_entries={}",
        cli.command.name(),
        cli.password_stdin,
        config.watch.len()
    );
    match &cli.command {
        Command::Unlock { archive } => {
            let mut transport = transport()?;
            transport.ensure_running()?;
            let mut passwords = password_source(cli.password_stdin)?;
            cmd_unlock(&mut transport, passwords.as_mut(), archive)
        }
        Command::Passwd { archive } => {
            let mut transport = transport()?;
            let mut passwords = password_source(cli.password_stdin)?;
            cmd_passwd(&mut transport, passwords.as_mut(), archive)
        }
        Command::Lock { archive, all } => cmd_lock(&mut transport()?, archive.as_deref(), *all),
        Command::Status { format } => cmd_status(&mut transport()?, *format),
        Command::Daemon { action } => cmd_daemon(action, cli.config.as_deref()),
        Command::Ls { archive, format } => {
            let mut transport = transport()?;
            let mut passwords = password_source(cli.password_stdin)?;
            cmd_ls(&mut transport, passwords.as_mut(), archive, *format)
        }
        Command::Get { archive, names, output } => {
            let mut transport = transport()?;
            let mut passwords = password_source(cli.password_stdin)?;
            cmd_get(&mut transport, passwords.as_mut(), archive, names, output.as_deref())
        }
        Command::Add {
            archive,
            paths,
            replace,
        } => {
            let mut transport = transport()?;
            let mut passwords = password_source(cli.password_stdin)?;
            cmd_add(&mut transport, passwords.as_mut(), archive, paths, *replace)
        }
        Command::Checkout { archive, duration } => {
            let mut transport = transport()?;
            let mut passwords = password_source(cli.password_stdin)?;
            cmd_checkout(&mut transport, passwords.as_mut(), archive, duration.as_deref())
        }
        Command::Checkin { id_or_archive, prune } => {
            let mut transport = transport()?;
            let mut passwords = password_source(cli.password_stdin)?;
            cmd_checkin(&mut transport, passwords.as_mut(), id_or_archive, *prune)
        }
        Command::Merge { dst, srcs } => {
            let mut transport = transport()?;
            let mut passwords = password_source(cli.password_stdin)?;
            cmd_merge(&mut transport, passwords.as_mut(), dst, srcs)
        }
        Command::Rm { archive, names, glob } => {
            let mut transport = transport()?;
            let mut passwords = password_source(cli.password_stdin)?;
            cmd_rm(&mut transport, passwords.as_mut(), archive, names, *glob)
        }
        Command::Mv { archive, from, to } => {
            let mut transport = transport()?;
            let mut passwords = password_source(cli.password_stdin)?;
            cmd_mv(&mut transport, passwords.as_mut(), archive, from, to)
        }
    }
}

fn transport() -> Result<SocketTransport> {
    Ok(SocketTransport::new(socket_path()?))
}

fn password_source(password_stdin: bool) -> Result<Box<dyn PasswordSource>> {
    if password_stdin {
        Ok(Box::new(StdinPasswords::from_stdin()?))
    } else {
        Ok(Box::new(TtyPasswords::default()))
    }
}

fn cmd_unlock(transport: &mut dyn Transport, passwords: &mut dyn PasswordSource, archive: &Path) -> Result<()> {
    let archive = identity(archive)?;
    let create = !archive
        .try_exists()
        .with_context(|| format!("cannot stat {}", archive.display()))?;
    client::unlock(transport, passwords, &utf8(&archive)?, create)?;
    if create {
        println!(
            "unlocked {} (new: the first add creates it with this password)",
            shown(&archive)
        );
    } else {
        println!("unlocked {}", shown(&archive));
    }
    Ok(())
}

/// The current password first (only when no key is cached), then the new one twice; see
/// [`client::passwd`].
fn cmd_passwd(transport: &mut dyn Transport, passwords: &mut dyn PasswordSource, archive: &Path) -> Result<()> {
    let archive = identity(archive)?;
    client::passwd(transport, passwords, &utf8(&archive)?)?;
    println!("changed the password of {}", shown(&archive));
    Ok(())
}

/// Needs no password: it only drops keys. One `locked <archive>` line per archive locked;
/// `--all` with nothing cached says so and succeeds.
fn cmd_lock(transport: &mut dyn Transport, archive: Option<&Path>, all: bool) -> Result<()> {
    let archive = archive.map(identity).transpose()?;
    let request = Request::Lock {
        archive: archive.as_deref().map(utf8).transpose()?,
        all,
    };
    match transport.send(&request)? {
        Response::Ok {
            result: OpResult::Locked { archives },
        } => {
            print!("{}", render_locked(&archives));
            Ok(())
        }
        Response::Error { message } => bail!(message),
        other => bail!("unexpected response to lock: {other:?}"),
    }
}

fn render_locked(archives: &[String]) -> String {
    if archives.is_empty() {
        return "nothing to lock\n".to_string();
    }
    archives
        .iter()
        .map(|archive| format!("locked {}\n", shown(archive)))
        .collect()
}

/// Expand globs and absolutize every path before anything is sent: a glob with no match fails
/// here, before the daemon writes anything. The entry names added or kept both ways are listed
/// under the counts. Sources the daemon archived but did not delete are named, and the exit is 1.
fn cmd_add(
    transport: &mut dyn Transport,
    passwords: &mut dyn PasswordSource,
    archive: &Path,
    args: &[String],
    replace: bool,
) -> Result<()> {
    let cwd = std::env::current_dir().context("cannot read the current directory")?;
    let paths = lokr::args::expand(args, &cwd)?;
    let archive = identity(archive)?;
    let request = Request::Add {
        archive: utf8(&archive)?,
        paths,
        cwd: utf8(&cwd)?,
        replace,
    };
    match client::request_with_password(transport, passwords, &request)? {
        OpResult::Added {
            added,
            replaced,
            unchanged,
            kept,
            entries,
            more,
        } => {
            print!(
                "{}",
                lokr::added::render(&shown(&archive), added, replaced, unchanged, &entries, more)
            );
            if kept.is_empty() {
                return Ok(());
            }
            let lines: Vec<String> = kept
                .iter()
                .map(|k| {
                    if k.left_at == k.path {
                        format!("  {}: {}", shown(&k.path), k.reason)
                    } else {
                        format!("  {} (now at {}): {}", shown(&k.path), shown(&k.left_at), k.reason)
                    }
                })
                .collect();
            bail!("{} sources archived but not deleted:\n{}", kept.len(), lines.join("\n"))
        }
        other => bail!("unexpected response to add: {other:?}"),
    }
}

/// Printed by every `lokr checkout`: until a checkin or expiry writes them back, edits exist only
/// on tmpfs.
fn durability_line(archive: &Path) -> String {
    format!(
        "edits are saved only by `lokr checkin {}`, or at expiry while its key is cached (an expiry without the key deletes them); until then they live on tmpfs and are lost on reboot, crash or power loss",
        shown(archive)
    )
}

/// stdout is the checkout dir alone, so `cd "$(lokr checkout x.7z)"` works; the id, the expiry
/// and the durability boundary go to stderr.
fn cmd_checkout(
    transport: &mut dyn Transport,
    passwords: &mut dyn PasswordSource,
    archive: &Path,
    duration: Option<&str>,
) -> Result<()> {
    let archive = identity(archive)?;
    let request = Request::Checkout {
        archive: utf8(&archive)?,
        duration: duration.map(lokr::duration::checked).transpose()?,
    };
    match client::request_with_password(transport, passwords, &request)? {
        OpResult::CheckedOut { id, dir, expires_at } => {
            println!("{dir}");
            eprintln!(
                "checkout {id} of {} expires {}",
                shown(&archive),
                lokr::time::local(&expires_at)
            );
            eprintln!("{}", durability_line(&archive));
            Ok(())
        }
        other => bail!("unexpected response to checkout: {other:?}"),
    }
}

/// An argument naming an existing file is an archive, sent as its identity so the daemon finds it
/// whatever its own cwd; a well-formed checkout id goes out as typed; anything else is neither.
fn cmd_checkin(
    transport: &mut dyn Transport,
    passwords: &mut dyn PasswordSource,
    id_or_archive: &str,
    prune: bool,
) -> Result<()> {
    let id_or_archive = if Path::new(id_or_archive).is_file() {
        utf8(&identity(Path::new(id_or_archive))?)?
    } else if lokr_ipc::is_checkout_id(id_or_archive) {
        id_or_archive.to_string()
    } else {
        bail!(
            "no archive at {}, and it is not a checkout id",
            shown(identity(Path::new(id_or_archive))?)
        );
    };
    let request = Request::Checkin { id_or_archive, prune };
    match client::request_with_password(transport, passwords, &request)? {
        OpResult::CheckedIn {
            id,
            archive,
            written,
            saved_as,
            deleted,
            deleted_more,
            deleted_unknown,
            pruned,
        } => {
            let archive = shown(&archive);
            let checked_in = lokr::checkin::CheckedIn {
                id: &id,
                archive: &archive,
                written,
                saved_as: &saved_as,
                deleted: &deleted,
                deleted_more,
                deleted_unknown,
                pruned,
            };
            print!("{}", lokr::checkin::render(&checked_in, prune));
            Ok(())
        }
        other => bail!("unexpected response to checkin: {other:?}"),
    }
}

/// Merge each SRC into DST in order, one daemon merge per SRC, and stop at the first that fails.
/// The SRCs before it are merged and deleted, the ones after it untouched, and the error names
/// them. A SRC given twice is refused before anything is sent.
fn cmd_merge(
    transport: &mut dyn Transport,
    passwords: &mut dyn PasswordSource,
    dst: &Path,
    srcs: &[PathBuf],
) -> Result<()> {
    let dst = identity(dst)?;
    let srcs = srcs.iter().map(|s| identity(s)).collect::<Result<Vec<_>>>()?;
    for (i, src) in srcs.iter().enumerate() {
        if srcs[..i].contains(src) {
            bail!("{} is given twice; name each SRC once", shown(src));
        }
    }
    for (i, src) in srcs.iter().enumerate() {
        if let Err(e) = merge_one(transport, passwords, src, &dst) {
            let rest = &srcs[i + 1..];
            if rest.is_empty() {
                return Err(e);
            }
            let rest: Vec<String> = rest.iter().map(shown).collect();
            return Err(e.wrap_err(format!("stopped at {}; not merged: {}", shown(src), rest.join(", "))));
        }
    }
    Ok(())
}

/// Each SRC entry DST already holds is deduped; one whose name holds other content in DST is added
/// under its keep-both name, and named here. Once DST durably holds every entry the daemon deletes
/// SRC; a SRC it kept is named after the counts, and is an error.
fn merge_one(transport: &mut dyn Transport, passwords: &mut dyn PasswordSource, src: &Path, dst: &Path) -> Result<()> {
    let request = Request::Merge {
        src: utf8(src)?,
        dst: utf8(dst)?,
    };
    match client::request_with_password(transport, passwords, &request)? {
        OpResult::Merged {
            added,
            deduped,
            renamed,
            kept,
        } => {
            println!(
                "merged {} into {}: added {added}, renamed {}, deduped {deduped}",
                shown(src),
                shown(dst),
                renamed.len()
            );
            for saved in renamed {
                println!(
                    "  {} holds other content in {}; the incoming entry is saved as {}",
                    saved.name,
                    shown(dst),
                    saved.saved_as
                );
            }
            match kept {
                None => Ok(()),
                Some(k) if k.left_at == k.path => bail!("{} merged but not deleted: {}", shown(&k.path), k.reason),
                Some(k) => bail!(
                    "{} merged but not deleted (now at {}): {}",
                    shown(&k.path),
                    shown(&k.left_at),
                    k.reason
                ),
            }
        }
        other => bail!("unexpected response to merge: {other:?}"),
    }
}

/// Operands go out as typed: the CLI never expands them, and the daemon classifies them by
/// `--glob` alone. The removed names are listed, control characters escaped.
fn cmd_rm(
    transport: &mut dyn Transport,
    passwords: &mut dyn PasswordSource,
    archive: &Path,
    names: &[String],
    glob: bool,
) -> Result<()> {
    let archive = identity(archive)?;
    let request = Request::Remove {
        archive: utf8(&archive)?,
        names: names.to_vec(),
        glob,
    };
    match client::request_with_password(transport, passwords, &request)? {
        OpResult::Removed { removed, names, more } => {
            print!("{}", lokr::removed::render(&shown(&archive), removed, &names, more));
            Ok(())
        }
        other => bail!("unexpected response to rm: {other:?}"),
    }
}

/// Operands go out as typed, `TO`'s trailing `/` included: the daemon reads it before it
/// normalizes. Each renamed entry is listed as `old -> new`.
fn cmd_mv(
    transport: &mut dyn Transport,
    passwords: &mut dyn PasswordSource,
    archive: &Path,
    from: &[String],
    to: &str,
) -> Result<()> {
    let archive = identity(archive)?;
    let request = Request::Move {
        archive: utf8(&archive)?,
        from: from.to_vec(),
        to: to.to_string(),
    };
    match client::request_with_password(transport, passwords, &request)? {
        OpResult::Moved { moved, entries, more } => {
            print!("{}", lokr::moved::render(&shown(&archive), moved, &entries, more));
            Ok(())
        }
        other => bail!("unexpected response to mv: {other:?}"),
    }
}

/// The archive as the daemon names it: absolute, parent canonical, no `..`. Every archive path the
/// CLI sends or shows goes through this.
fn identity(path: &Path) -> Result<PathBuf> {
    archive_identity(path).with_context(|| format!("cannot resolve {}", path.display()))
}

/// The wire carries paths as strings; a lossy conversion would name a different file.
fn utf8(path: &Path) -> Result<String> {
    match path.to_str() {
        Some(text) => Ok(text.to_string()),
        None => bail!("{} is not valid UTF-8", path.display()),
    }
}

/// Lists names in daemon order (sorted). Reads the header only, so a locked archive costs one
/// password prompt and no decode.
fn cmd_ls(
    transport: &mut dyn Transport,
    passwords: &mut dyn PasswordSource,
    archive: &Path,
    format: Option<Format>,
) -> Result<()> {
    let archive = identity(archive)?;
    let request = Request::List {
        archive: utf8(&archive)?,
    };
    match client::request_with_password(transport, passwords, &request)? {
        OpResult::Listed { entries, more } => {
            let format = output::resolve_format(format, std::io::stdout().is_terminal());
            print!("{}", output::render_listing(&entries, more, format)?);
            Ok(())
        }
        other => bail!("unexpected response to ls: {other:?}"),
    }
}

/// The output directory is resolved here, canonical, so the daemon writes where the user meant
/// whatever its own cwd. Operands go out as typed, like rm's.
fn cmd_get(
    transport: &mut dyn Transport,
    passwords: &mut dyn PasswordSource,
    archive: &Path,
    names: &[String],
    output: Option<&Path>,
) -> Result<()> {
    let archive = identity(archive)?;
    let dir = match output {
        Some(dir) => dir.to_path_buf(),
        None => std::env::current_dir().context("cannot read the current directory")?,
    };
    let dir = dir
        .canonicalize()
        .with_context(|| format!("cannot resolve output directory {}", shown(&dir)))?;
    if !dir.is_dir() {
        bail!("output directory {} is not a directory", shown(&dir));
    }
    let request = Request::Get {
        archive: utf8(&archive)?,
        names: names.to_vec(),
        dir: utf8(&dir)?,
    };
    match client::request_with_password(transport, passwords, &request)? {
        OpResult::Got {
            dir,
            written,
            names,
            more,
        } => {
            print!(
                "{}",
                lokr::got::render(&shown(&archive), &shown(&dir), written, &names, more)
            );
            Ok(())
        }
        other => bail!("unexpected response to get: {other:?}"),
    }
}

/// `config` is `lokr --config`: `install` forwards it, canonical, into the unit's `ExecStart`.
fn cmd_daemon(action: &DaemonAction, config: Option<&Path>) -> Result<()> {
    let manager = service::SystemctlUser;
    match action {
        DaemonAction::Install => {
            let lokr_exe = std::env::current_exe().context("cannot find the running lokr binary")?;
            let config = config
                .map(|path| {
                    path.canonicalize()
                        .with_context(|| format!("cannot resolve config path {}", path.display()))
                })
                .transpose()?;
            let unit = service::install(&unit_dir()?, &lokr_exe, config.as_deref(), &manager)?;
            println!("installed {} and started lokr-daemon", unit.display());
            Ok(())
        }
        DaemonAction::Uninstall => {
            let unit = unit_dir()?.join(service::UNIT_NAME);
            if service::uninstall(&unit_dir()?, &manager)? {
                println!("removed {}", unit.display());
            } else {
                println!("lokr-daemon is not installed: no {}", unit.display());
            }
            Ok(())
        }
        DaemonAction::Start => cmd_daemon_control(service::Control::Start, &manager),
        DaemonAction::Stop => cmd_daemon_control(service::Control::Stop, &manager),
        DaemonAction::Restart => cmd_daemon_control(service::Control::Restart, &manager),
        DaemonAction::Status => {
            let state = service::unit_status(&manager)?;
            let socket = socket_path()?;
            let answers = SocketTransport::new(socket.clone()).ensure_running().is_ok();
            print!("{}", service::render_status(&state, &socket, answers));
            Ok(())
        }
    }
}

fn cmd_daemon_control(action: service::Control, manager: &dyn service::UserManager) -> Result<()> {
    service::control(&unit_dir()?, action, manager)?;
    if action.drops_keys() {
        println!(
            "{} lokr-daemon; cached keys dropped: run lokr unlock <archive>",
            action.done()
        );
    } else {
        println!("{} lokr-daemon", action.done());
    }
    Ok(())
}

/// `$XDG_CONFIG_HOME/systemd/user`, where a user unit lives.
fn unit_dir() -> Result<PathBuf> {
    let config = lokr_core::config::xdg_config_dir().ok_or_else(|| eyre::eyre!("cannot find the config dir"))?;
    Ok(config.join("systemd").join("user"))
}

fn socket_path() -> Result<PathBuf> {
    let runtime_dir = lokr_core::runtime::runtime_dir()?;
    lokr_core::runtime::check_socket_len(&runtime_dir)?;
    Ok(lokr_core::runtime::socket_path(&runtime_dir))
}

fn cmd_status(transport: &mut dyn Transport, format: Option<Format>) -> Result<()> {
    match transport.send(&Request::Status)? {
        Response::Ok {
            result: OpResult::Status(report),
        } => {
            let format = output::resolve_format(format, std::io::stdout().is_terminal());
            print!("{}", output::render(&StatusView::of(&report, format), format)?);
            Ok(())
        }
        Response::Error { message } => bail!(message),
        other => bail!("unexpected response to status: {other:?}"),
    }
}

/// `status` as printed: the report with each checkout expiry in local time. YAML is for a person,
/// so its paths read `~/...`; JSON is for scripts, so its paths stay canonical.
#[derive(Serialize)]
struct StatusView {
    unlocked: Vec<String>,
    checkouts: Vec<CheckoutView>,
    watchers: Vec<WatcherView>,
    memory: MemoryView,
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
struct CheckoutView {
    id: String,
    archive: String,
    expires: String,
    unsaved_edits: bool,
    /// `lokr unlock <archive>` when the archive has no key cached, so edits would not survive
    /// expiry.
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<String>,
}

impl CheckoutView {
    /// The daemon's fix names the canonical archive path; YAML shows it as `~/...` like the
    /// `archive` line.
    fn of(info: &CheckoutInfo, format: Format) -> Self {
        let archive = status_path(&info.archive, format);
        Self {
            id: info.id.clone(),
            fix: info.fix.as_ref().map(|fix| fix.replace(&info.archive, &archive)),
            archive,
            expires: lokr::time::local(&info.expires_at),
            unsaved_edits: info.unsaved_edits,
        }
    }
}

#[derive(Serialize)]
struct WatcherView {
    path: String,
    archive: String,
    /// `watching`, `waiting for key`, `key error` or `inactive`.
    state: &'static str,
    pending: u64,
    /// Why the watcher is `key error` or `inactive`.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    /// What to do about the state, when something can be done.
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<String>,
}

/// How `status` writes a path: `~/...` for YAML, canonical for JSON.
fn status_path(path: &str, format: Format) -> String {
    match format {
        Format::Yaml => shown(path),
        Format::Json => path.to_string(),
    }
}

impl WatcherView {
    fn of(info: &WatcherInfo, format: Format) -> Self {
        let archive = status_path(&info.archive, format);
        let (state, pending, reason, fix) = match &info.state {
            WatchState::Watching { pending } => ("watching", *pending, None, None),
            WatchState::WaitingForKey { pending } => (
                "waiting for key",
                *pending,
                None,
                Some(format!("lokr unlock {archive}")),
            ),
            WatchState::KeyError { pending, message } => (
                "key error",
                *pending,
                Some(message.clone()),
                Some(format!("fix the key error in reason, then run lokr unlock {archive}")),
            ),
            WatchState::Inactive { reason } => (
                "inactive",
                0,
                Some(reason.clone()),
                Some("fix that watch entry in the lokr config, then lokr daemon restart".to_string()),
            ),
        };
        Self {
            path: status_path(&info.path, format),
            archive,
            state,
            pending,
            reason,
            fix,
        }
    }
}

impl StatusView {
    fn of(report: &StatusReport, format: Format) -> Self {
        Self {
            unlocked: report.unlocked.iter().map(|path| status_path(path, format)).collect(),
            checkouts: report
                .checkouts
                .iter()
                .map(|info| CheckoutView::of(info, format))
                .collect(),
            watchers: report
                .watchers
                .iter()
                .map(|info| WatcherView::of(info, format))
                .collect(),
            memory: MemoryView::of(report.memory, format),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(state: WatchState) -> WatcherInfo {
        WatcherInfo {
            path: "/w".into(),
            archive: "/w/w.7z".into(),
            state,
        }
    }

    fn json_view(info: &WatcherInfo) -> WatcherView {
        WatcherView::of(info, Format::Json)
    }

    fn json(state: WatchState) -> String {
        serde_json::to_string(&WatcherView::of(&info(state), Format::Json)).expect("json")
    }

    /// G4: each state renders its words, its pending count, and the fix when one applies.
    #[test]
    fn watcher_view_names_the_state_pending_and_fix() {
        assert_eq!(
            json(WatchState::Watching { pending: 2 }),
            r#"{"path":"/w","archive":"/w/w.7z","state":"watching","pending":2}"#
        );
        assert_eq!(
            json(WatchState::WaitingForKey { pending: 1 }),
            r#"{"path":"/w","archive":"/w/w.7z","state":"waiting for key","pending":1,"fix":"lokr unlock /w/w.7z"}"#
        );
        assert_eq!(
            json(WatchState::KeyError {
                pending: 3,
                message: "cannot stat /w/w.7z".into()
            }),
            r#"{"path":"/w","archive":"/w/w.7z","state":"key error","pending":3,"reason":"cannot stat /w/w.7z","fix":"fix the key error in reason, then run lokr unlock /w/w.7z"}"#
        );
        assert_eq!(
            json(WatchState::Inactive {
                reason: "watch path /w does not exist".into()
            }),
            r#"{"path":"/w","archive":"/w/w.7z","state":"inactive","pending":0,"reason":"watch path /w does not exist","fix":"fix that watch entry in the lokr config, then lokr daemon restart"}"#
        );
    }

    /// E1: YAML is read by a person, so a path under the home dir reads `~/...`; JSON is read by a
    /// script and keeps the canonical path, in the fix text too.
    #[test]
    fn status_paths_are_shown_in_yaml_and_canonical_in_json() {
        let home = std::env::home_dir().expect("a home dir");
        let archive = home.join("w/w.7z").display().to_string();
        let info = WatcherInfo {
            path: home.join("w").display().to_string(),
            archive: archive.clone(),
            state: WatchState::WaitingForKey { pending: 0 },
        };
        let yaml = WatcherView::of(&info, Format::Yaml);
        assert_eq!((yaml.path.as_str(), yaml.archive.as_str()), ("~/w", "~/w/w.7z"));
        assert_eq!(yaml.fix.as_deref(), Some("lokr unlock ~/w/w.7z"));
        let json = WatcherView::of(&info, Format::Json);
        assert_eq!((json.path, json.archive), (info.path.clone(), archive.clone()));
        assert_eq!(json.fix, Some(format!("lokr unlock {archive}")));
        assert_eq!(status_path("/srv/box.7z", Format::Yaml), "/srv/box.7z");
    }

    /// A checkout whose archive has no key shows the daemon's `lokr unlock` fix, with the archive
    /// shown `~/...` in YAML and canonical in JSON; a keyed checkout has no fix line.
    #[test]
    fn checkout_fix_follows_the_archive_path_format() {
        let home = std::env::home_dir().expect("a home dir");
        let archive = home.join("box.7z").display().to_string();
        let info = CheckoutInfo {
            id: "0123abcd".into(),
            archive: archive.clone(),
            expires_at: "2026-11-27T18:00:00Z".into(),
            unsaved_edits: true,
            fix: Some(format!("lokr unlock {archive}")),
        };
        assert_eq!(
            CheckoutView::of(&info, Format::Yaml).fix.as_deref(),
            Some("lokr unlock ~/box.7z")
        );
        assert_eq!(
            CheckoutView::of(&info, Format::Json).fix,
            Some(format!("lokr unlock {archive}"))
        );
        let keyed = CheckoutInfo { fix: None, ..info };
        let json = serde_json::to_string(&CheckoutView::of(&keyed, Format::Json)).expect("json");
        assert!(!json.contains("fix"), "{json}");
    }

    #[test]
    fn locked_lines_name_each_archive_or_say_nothing_to_lock() {
        assert_eq!(render_locked(&[]), "nothing to lock\n");
        assert_eq!(
            render_locked(&["/srv/a.7z".to_string(), "/srv/b.7z".to_string()]),
            "locked /srv/a.7z\nlocked /srv/b.7z\n"
        );
    }

    /// Answers every request with one canned reply.
    struct Canned(Option<Response>);

    impl Transport for Canned {
        fn send(&mut self, _: &Request) -> Result<Response> {
            Ok(self.0.take().expect("one request"))
        }
    }

    fn merge_reply(kept: Option<lokr_ipc::KeptSource>) -> Canned {
        Canned(Some(Response::Ok {
            result: OpResult::Merged {
                added: 1,
                deduped: 0,
                renamed: Vec::new(),
                kept,
            },
        }))
    }

    fn merge_error(kept: Option<lokr_ipc::KeptSource>) -> Option<String> {
        let mut passwords = StdinPasswords::new(&b""[..]);
        cmd_merge(
            &mut merge_reply(kept),
            &mut passwords,
            Path::new("/tmp/dst.7z"),
            &[PathBuf::from("/tmp/src.7z")],
        )
        .err()
        .map(|e| format!("{e:#}"))
    }

    /// A deleted SRC is a plain success (main exits 0); a kept one is an error (main exits 1) whose
    /// line names SRC and the reason, plus where it is now when that is not its own path.
    #[test]
    fn merge_kept_src_is_an_error_naming_where_it_is() {
        assert_eq!(merge_error(None), None);
        let at_path = lokr_ipc::KeptSource {
            path: "/tmp/src.7z".into(),
            left_at: "/tmp/src.7z".into(),
            reason: "SRC changed during the merge".into(),
        };
        assert_eq!(
            merge_error(Some(at_path)).as_deref(),
            Some("/tmp/src.7z merged but not deleted: SRC changed during the merge")
        );
        let staged = lokr_ipc::KeptSource {
            path: "/tmp/src.7z".into(),
            left_at: "/tmp/.src.7z.lokr-del-7".into(),
            reason: "SRC's name was taken".into(),
        };
        assert_eq!(
            merge_error(Some(staged)).as_deref(),
            Some("/tmp/src.7z merged but not deleted (now at /tmp/.src.7z.lokr-del-7): SRC's name was taken")
        );
    }

    /// Answers each request with the next reply, and records which SRC each merge named.
    struct Script {
        replies: Vec<Response>,
        sent: Vec<String>,
    }

    impl Transport for Script {
        fn send(&mut self, request: &Request) -> Result<Response> {
            if let Request::Merge { src, dst } = request {
                assert_eq!(dst, "/tmp/dst.7z", "every merge names DST");
                self.sent.push(src.clone());
            }
            Ok(self.replies.remove(0))
        }
    }

    fn merged() -> Response {
        Response::Ok {
            result: OpResult::Merged {
                added: 1,
                deduped: 0,
                renamed: Vec::new(),
                kept: None,
            },
        }
    }

    fn merge_srcs(replies: Vec<Response>, srcs: &[&str]) -> (Vec<String>, Option<String>) {
        let mut script = Script {
            replies,
            sent: Vec::new(),
        };
        let mut passwords = StdinPasswords::new(&b""[..]);
        let srcs: Vec<PathBuf> = srcs.iter().map(PathBuf::from).collect();
        let err = cmd_merge(&mut script, &mut passwords, Path::new("/tmp/dst.7z"), &srcs)
            .err()
            .map(|e| format!("{e:#}"));
        (script.sent, err)
    }

    #[test]
    fn merge_sends_one_merge_per_src_in_order() {
        let (sent, err) = merge_srcs(
            vec![merged(), merged(), merged()],
            &["/tmp/a.7z", "/tmp/b.7z", "/tmp/c.7z"],
        );
        assert_eq!(err, None);
        assert_eq!(sent, ["/tmp/a.7z", "/tmp/b.7z", "/tmp/c.7z"]);
    }

    /// A failed SRC stops the run: the later SRCs are never sent, and the error names them.
    #[test]
    fn merge_stops_at_the_first_failed_src_naming_the_rest() {
        let refused = Response::Error {
            message: "no archive at /tmp/b.7z".into(),
        };
        let (sent, err) = merge_srcs(
            vec![merged(), refused],
            &["/tmp/a.7z", "/tmp/b.7z", "/tmp/c.7z", "/tmp/d.7z"],
        );
        assert_eq!(sent, ["/tmp/a.7z", "/tmp/b.7z"]);
        assert_eq!(
            err.as_deref(),
            Some("stopped at /tmp/b.7z; not merged: /tmp/c.7z, /tmp/d.7z: no archive at /tmp/b.7z")
        );
    }

    /// The last SRC failing has nothing left to name: its error goes out as the daemon wrote it.
    #[test]
    fn merge_failing_last_src_keeps_the_daemon_error() {
        let refused = Response::Error {
            message: "no archive at /tmp/b.7z".into(),
        };
        let (_, err) = merge_srcs(vec![merged(), refused], &["/tmp/a.7z", "/tmp/b.7z"]);
        assert_eq!(err.as_deref(), Some("no archive at /tmp/b.7z"));
    }

    #[test]
    fn merge_refuses_a_src_given_twice_before_sending() {
        let (sent, err) = merge_srcs(Vec::new(), &["/tmp/a.7z", "/tmp/b.7z", "/tmp/a.7z"]);
        assert!(sent.is_empty(), "{sent:?}");
        assert_eq!(err.as_deref(), Some("/tmp/a.7z is given twice; name each SRC once"));
    }

    #[test]
    fn mv_takes_one_or_more_sources_and_a_target() {
        let Command::Mv { from, to, .. } = Cli::try_parse_from(["lokr", "mv", "b.7z", "a", "b", "dir/"])
            .expect("parse")
            .command
        else {
            panic!("not mv");
        };
        assert_eq!((from, to.as_str()), (vec!["a".to_string(), "b".to_string()], "dir/"));
        assert!(Cli::try_parse_from(["lokr", "mv", "b.7z", "a"]).is_err());
        assert!(Cli::try_parse_from(["lokr", "mv", "b.7z"]).is_err());
    }

    #[test]
    fn lock_takes_an_archive_or_all_but_not_both_or_neither() {
        assert!(Cli::try_parse_from(["lokr", "lock", "a.7z"]).is_ok());
        assert!(Cli::try_parse_from(["lokr", "lock", "--all"]).is_ok());
        assert!(Cli::try_parse_from(["lokr", "lock"]).is_err());
        assert!(Cli::try_parse_from(["lokr", "lock", "a.7z", "--all"]).is_err());
    }

    /// C4: the fix follows the cause. A key error unrelated to the watch config points at the key.
    #[test]
    fn watcher_fix_matches_the_cause() {
        let key_error = json_view(&info(WatchState::KeyError {
            pending: 0,
            message: "cannot stat /w/w.7z".into(),
        }));
        assert_eq!(key_error.reason.as_deref(), Some("cannot stat /w/w.7z"));
        let fix = key_error.fix.expect("key error has a fix");
        assert!(fix.contains("lokr unlock /w/w.7z"), "{fix}");
        assert!(!fix.contains("config"), "{fix}");
        let inactive = json_view(&info(WatchState::Inactive {
            reason: "watch path /w does not exist".into(),
        }));
        assert_eq!(inactive.reason.as_deref(), Some("watch path /w does not exist"));
        let fix = inactive.fix.expect("inactive has a fix");
        assert!(fix.contains("config") && fix.contains("lokr daemon restart"), "{fix}");
        assert!(!fix.contains("unlock"), "{fix}");
        let watching = json_view(&info(WatchState::Watching { pending: 0 }));
        assert!(watching.reason.is_none() && watching.fix.is_none());
    }
}
