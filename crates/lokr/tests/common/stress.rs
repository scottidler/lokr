//! The stress harness: the large size `L` from `LOKR_STRESS_MIB`, daemons under the systemd user
//! open-file limits, a free-space check, the per-step memory probe and the codec baseline `B`,
//! and the diagnostics a failure prints.
//!
//! Peak RSS (`VmHWM`) is a lifetime peak, so a [`Stress`] builds state in a setup daemon and runs
//! every measured step in a fresh daemon: start it, hand it its keys with `lokr unlock`, read
//! `VmRSS`, run the step, read `VmHWM`. Growth is the difference. A streaming step must grow by
//! less than `B + L/2`; a step that held a whole large file in memory would grow by `L`.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::OnceLock;
use std::time::Instant;

use lokr_core::testdata::{self, Generated, Model};
use nix::sys::resource::rlim_t;

use super::{Daemon, Env, text};

pub const MIB: u64 = 1024 * 1024;
/// The systemd user manager's defaults (`DefaultLimitNOFILESoft` / `...Hard`): what the installed
/// daemon starts with.
pub const NOFILE_SOFT: rlim_t = 1024;
pub const NOFILE_HARD: rlim_t = 524_288;
const DEFAULT_MIB: u64 = 3584;
const MIN_MIB: u64 = 64;
const BASELINE_LEN: u64 = 16 * MIB;
const BASELINE_PW: &str = "Basalt-Ledger-1616-baseline";

/// `L` in bytes: `LOKR_STRESS_MIB` MiB, 3584 (30 minutes of 1080p30 video) when unset. Below 64,
/// or not a number, is refused.
pub fn large_len() -> u64 {
    mib_from(std::env::var("LOKR_STRESS_MIB").ok().as_deref()) * MIB
}

/// `L` in MiB from the value of `LOKR_STRESS_MIB`.
pub fn mib_from(value: Option<&str>) -> u64 {
    let Some(value) = value else {
        return DEFAULT_MIB;
    };
    let mib: u64 = value
        .trim()
        .parse()
        .unwrap_or_else(|e| panic!("LOKR_STRESS_MIB={value:?} is not a whole number of MiB: {e}"));
    assert!(
        mib >= MIN_MIB,
        "LOKR_STRESS_MIB={mib} is below the {MIN_MIB} MiB minimum: the memory bound needs files well above the codec's own memory"
    );
    mib
}

/// A process's `VmRSS` or `VmHWM` in bytes, from `/proc/<pid>/status` (mode 0444, readable even
/// though the daemon is non-dumpable).
pub fn proc_status_bytes(pid: i32, field: &str) -> u64 {
    let status =
        fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_else(|e| panic!("read /proc/{pid}/status: {e}"));
    parse_status_kib(&status, field).unwrap_or_else(|| panic!("/proc/{pid}/status has no {field} line")) * 1024
}

/// The `field` line of a `/proc/<pid>/status` text, in KiB.
pub fn parse_status_kib(status: &str, field: &str) -> Option<u64> {
    let line = status.lines().find(|l| l.split(':').next() == Some(field))?;
    let mut words = line.split_whitespace().skip(1);
    let value = words.next()?.parse().ok()?;
    (words.next() == Some("kB")).then_some(value)
}

/// The mount point that holds `path`: the longest mount point in `/proc/self/mounts` that is a
/// prefix of it.
pub fn mount_of(path: &Path) -> PathBuf {
    let mounts = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    mounts
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .map(|point| PathBuf::from(point.replace("\\040", " ")))
        .filter(|point| path.starts_with(point))
        .max_by_key(|point| point.as_os_str().len())
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Bytes free to an unprivileged writer on the filesystem holding `path`.
pub fn free_bytes(path: &Path) -> u64 {
    let stat = nix::sys::statvfs::statvfs(path).unwrap_or_else(|e| panic!("statvfs {}: {e}", path.display()));
    stat.blocks_available() * stat.fragment_size()
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / MIB as f64
}

/// The codec baseline `B`: the growth of a fresh daemon adding one 16 MiB incompressible file.
/// LZMA2 at preset 6 has an 8 MiB dictionary, so `B` is mostly fixed codec memory. Measured once
/// per test process, by whichever test runs first.
pub fn codec_baseline() -> u64 {
    static BASELINE: OnceLock<u64> = OnceLock::new();
    *BASELINE.get_or_init(|| {
        let env = Env::new();
        let mut model = Model::new();
        model.generated("baseline.bin", Generated::incompressible("baseline.bin", BASELINE_LEN));
        testdata::write_tree(&env.work(), &model).expect("write the baseline file");
        let mut daemon = env.start_daemon_with_nofile(NOFILE_SOFT, NOFILE_HARD);
        let archive = env.work().join("baseline.7z");
        unlock(&env, &archive, BASELINE_PW);
        let pid = daemon.pid().as_raw();
        let before = proc_status_bytes(pid, "VmRSS");
        let started = Instant::now();
        let out = env.lokr(&["--password-stdin", "add", "baseline.7z", "baseline.bin"], "");
        let wall = started.elapsed();
        let peak = proc_status_bytes(pid, "VmHWM");
        assert!(
            out.status.success(),
            "baseline add failed ({:?}):\n{}",
            daemon.try_wait(),
            text(&out.stderr)
        );
        let baseline = peak.saturating_sub(before);
        eprintln!(
            "stress: codec baseline B = {:.1} MiB (fresh daemon adding 16 MiB incompressible, {:.2} s)",
            mib(baseline),
            wall.as_secs_f64()
        );
        let _ = daemon.terminate();
        baseline
    })
}

/// `lokr --password-stdin unlock <archive>` of a new archive (the password twice); it must exit 0.
pub fn unlock(env: &Env, archive: &Path, password: &str) {
    let out = env.lokr(
        &["--password-stdin", "unlock", &archive.display().to_string()],
        &format!("{password}\n{password}\n"),
    );
    assert!(
        out.status.success(),
        "unlock {}: {}",
        archive.display(),
        text(&out.stderr)
    );
}

/// What a measured step promises about memory.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bound {
    /// The step streams: growth must stay under `B + L/2`.
    Streaming,
    /// The step re-encodes a decoded block in memory (`write.rs`); growth is recorded only.
    Recorded,
}

struct Row {
    step: String,
    bound: Bound,
    growth: u64,
    wall: f64,
}

/// One stress test: its `Env`, `L`, `B`, the daemon it is running, the step it is on, and the
/// rows it has measured. On a panic, drop prints the step, the mount and its free space, the
/// daemon's open-file limit and its exit status.
pub struct Stress {
    pub env: Env,
    pub large: u64,
    pub baseline: u64,
    name: &'static str,
    step: String,
    daemon: Option<Daemon>,
    rows: Vec<Row>,
}

impl Stress {
    /// A new test with a fresh `Env`, after checking the filesystem under it has `need` bytes free.
    pub fn new(name: &'static str, need: impl FnOnce(u64) -> u64) -> Self {
        let large = large_len();
        let baseline = codec_baseline();
        let stress = Self {
            env: Env::new(),
            large,
            baseline,
            name,
            step: "free-space check".to_string(),
            daemon: None,
            rows: Vec::new(),
        };
        eprintln!(
            "stress: {name}: L = {} MiB, B = {:.1} MiB, streaming bound B + L/2 = {:.1} MiB",
            large / MIB,
            mib(baseline),
            mib(stress.streaming_bound())
        );
        stress.check_space(need(large));
        stress
    }

    pub fn streaming_bound(&self) -> u64 {
        self.baseline + self.large / 2
    }

    fn check_space(&self, need: u64) {
        let root = self.env.root();
        let free = free_bytes(&root);
        assert!(
            free >= need,
            "{} has {:.1} MiB free under {}; this test needs {:.1} MiB: {:.1} MiB short",
            mount_of(&root).display(),
            mib(free),
            root.display(),
            mib(need),
            mib(need - free)
        );
    }

    /// Name the step a failure will be reported against.
    pub fn step(&mut self, step: impl Into<String>) {
        self.step = step.into();
    }

    /// Start a setup daemon under the systemd open-file limits; it replaces any running daemon.
    pub fn start_setup(&mut self) {
        self.stop();
        self.daemon = Some(self.env.start_daemon_with_nofile(NOFILE_SOFT, NOFILE_HARD));
    }

    /// SIGTERM the running daemon, if any, and wait for a clean exit (it saves checkout edits).
    pub fn stop(&mut self) {
        if let Some(daemon) = self.daemon.take() {
            let status = daemon.terminate();
            assert!(status.success(), "{}: lokr-daemon exited {status}", self.step);
        }
    }

    /// Run `step` as a measured step: a fresh daemon under the systemd open-file limits, each of
    /// `keys` unlocked, then `VmRSS`, the step, `VmHWM`. Records and prints the growth and wall
    /// time, asserts a [`Bound::Streaming`] step stays under `B + L/2`, and stops the daemon.
    pub fn measure<T>(&mut self, step: &str, bound: Bound, keys: &[(&Path, &str)], run: impl FnOnce(&Env) -> T) -> T {
        self.step(step);
        self.start_setup();
        for (archive, password) in keys {
            unlock(&self.env, archive, password);
        }
        let pid = self.daemon.as_ref().expect("daemon").pid().as_raw();
        let before = proc_status_bytes(pid, "VmRSS");
        let started = Instant::now();
        let result = run(&self.env);
        let wall = started.elapsed().as_secs_f64();
        let peak = proc_status_bytes(pid, "VmHWM");
        let growth = peak.saturating_sub(before);
        let row = Row {
            step: step.to_string(),
            bound,
            growth,
            wall,
        };
        eprintln!("{}", self.render_row(&row));
        self.rows.push(row);
        if bound == Bound::Streaming {
            assert!(
                growth < self.streaming_bound(),
                "{step}: the daemon grew {:.1} MiB, over the streaming bound B + L/2 = {:.1} MiB",
                mib(growth),
                mib(self.streaming_bound())
            );
        }
        self.stop();
        result
    }

    fn render_row(&self, row: &Row) -> String {
        let bound = match row.bound {
            Bound::Streaming => format!("< {:.1}", mib(self.streaming_bound())),
            Bound::Recorded => "recorded".to_string(),
        };
        format!(
            "stress: {} | L {} MiB | B {:.1} MiB | {} | growth {:.1} MiB | bound {bound} | {:.2} s",
            self.name,
            self.large / MIB,
            mib(self.baseline),
            row.step,
            mib(row.growth),
            row.wall
        )
    }

    /// The test's table: one row per measured step.
    pub fn finish(mut self) {
        self.stop();
        let mut table = format!(
            "stress: {} table (L = {} MiB, B = {:.1} MiB)\n| step | growth MiB | bound MiB | wall s |\n|---|---|---|---|\n",
            self.name,
            self.large / MIB,
            mib(self.baseline)
        );
        for row in &self.rows {
            let bound = match row.bound {
                Bound::Streaming => format!("< {:.1}", mib(self.streaming_bound())),
                Bound::Recorded => "recorded".to_string(),
            };
            let _ = writeln!(
                table,
                "| {} | {:.1} | {bound} | {:.2} |",
                row.step,
                mib(row.growth),
                row.wall
            );
        }
        eprint!("{table}");
    }

    /// `lokr --password-stdin <args>` with `stdin`; it must exit 0. Returns stdout.
    pub fn lokr_ok(&self, args: &[&str], stdin: &str) -> String {
        lokr_ok(&self.env, args, stdin)
    }

    /// What a failure prints: the step, the mount and its free space, the daemon's open-file
    /// limit and its exit status.
    fn diagnostics(&mut self) -> String {
        let root = self.env.root();
        let mut out = format!(
            "stress: {} FAILED at step {:?}\n  mount {}: {:.1} MiB free\n",
            self.name,
            self.step,
            mount_of(&root).display(),
            mib(free_bytes(&root))
        );
        match self.daemon.as_mut() {
            None => out.push_str("  no daemon running at the failure\n"),
            Some(daemon) => {
                let pid = daemon.pid().as_raw();
                let limit = fs::read_to_string(format!("/proc/{pid}/limits"))
                    .ok()
                    .and_then(|limits| {
                        limits
                            .lines()
                            .find(|l| l.starts_with("Max open files"))
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| "unreadable".to_string());
                let status = match daemon.try_wait() {
                    None => "still running".to_string(),
                    Some(status) => status.to_string(),
                };
                let _ = writeln!(out, "  daemon pid {pid}: {limit}\n  daemon exit status: {status}");
            }
        }
        out
    }
}

impl Drop for Stress {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let diagnostics = self.diagnostics();
            eprint!("{diagnostics}");
        }
    }
}

/// `lokr --password-stdin <args>` with `stdin`; it must exit 0. Returns stdout.
pub fn lokr_ok(env: &Env, args: &[&str], stdin: &str) -> String {
    let out = lokr(env, args, stdin);
    assert!(
        out.status.success(),
        "lokr {args:?} failed:\nstdout: {}\nstderr: {}",
        text(&out.stdout),
        text(&out.stderr)
    );
    text(&out.stdout)
}

pub fn lokr(env: &Env, args: &[&str], stdin: &str) -> Output {
    let mut all = vec!["--password-stdin"];
    all.extend_from_slice(args);
    env.lokr(&all, stdin)
}
