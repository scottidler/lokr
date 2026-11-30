//! Process hardening at startup: not dumpable (no ptrace by other same-uid processes without
//! CAP_SYS_PTRACE, no core dump), and a core size limit of zero. sevenz-rust2 keeps unzeroed key
//! copies (`KEY_CACHE`, cloned `Password`s); these two calls keep them out of core dumps. Either
//! call failing is fatal: the daemon must not hold keys unhardened.
//!
//! Startup also raises the soft open-file limit to the hard one. An add or watch batch holds every
//! source open until its encode, and systemd's user manager starts services at a soft limit of 1024
//! (`DefaultLimitNOFILESoft`), so a batch of about 1,000 files would fail with EMFILE. That raise
//! failing is logged at warn and is not fatal: it limits batch size, not custody.
//!
//! [`lock_memory`] then keeps every page out of swap with `mlockall`, but only when the hard
//! `RLIMIT_MEMLOCK` is unlimited. Under a finite limit (8 MiB on a stock desktop, below the
//! daemon's own RSS) `mlockall(MCL_CURRENT)` fails, and with `MCL_FUTURE` every later allocation
//! past the limit would fail, so the daemon runs unlocked and `lokr status` says so.

use eyre::{Context, Result};
use lokr_ipc::MemoryLock;
use nix::libc;
use nix::sys::mman::{MlockAllFlags, mlockall};
use nix::sys::prctl;
use nix::sys::resource::{RLIM_INFINITY, Resource, getrlimit, rlim_t, setrlimit};

/// Make this process non-dumpable and set `RLIMIT_CORE` to 0 (soft and hard), then raise the
/// soft `RLIMIT_NOFILE` to its hard limit.
pub fn harden() -> Result<()> {
    harden_with(|| prctl::set_dumpable(false), || setrlimit(Resource::RLIMIT_CORE, 0, 0))?;
    raise_open_file_limit_with(
        || getrlimit(Resource::RLIMIT_NOFILE),
        |soft, hard| setrlimit(Resource::RLIMIT_NOFILE, soft, hard),
    );
    Ok(())
}

/// Lock every current and future page of the process into RAM when the hard `RLIMIT_MEMLOCK`
/// allows it; otherwise report [`MemoryLock::NotLocked`] with the hard limit.
pub fn lock_memory() -> Result<MemoryLock> {
    lock_memory_with(
        || getrlimit(Resource::RLIMIT_MEMLOCK),
        |soft, hard| setrlimit(Resource::RLIMIT_MEMLOCK, soft, hard),
        // nix 0.32's `MlockAllFlags` has no `MCL_ONFAULT`: without it, `MCL_FUTURE` faults in every
        // new mapping whole (each thread's stack reservation included).
        || {
            mlockall(MlockAllFlags::from_bits_retain(
                libc::MCL_CURRENT | libc::MCL_FUTURE | libc::MCL_ONFAULT,
            ))
        },
    )
}

/// [`lock_memory`] with the three system calls injected. A hard limit of `RLIM_INFINITY` raises
/// the soft limit to match and calls `mlockall`; any of those failing is fatal, since the daemon
/// would hold keys in swappable memory while claiming otherwise. A finite hard limit is logged at
/// warn with the fix and returned as [`MemoryLock::NotLocked`].
pub fn lock_memory_with(
    get: impl FnOnce() -> nix::Result<(rlim_t, rlim_t)>,
    set: impl FnOnce(rlim_t, rlim_t) -> nix::Result<()>,
    lock_all: impl FnOnce() -> nix::Result<()>,
) -> Result<MemoryLock> {
    let (soft, hard) = get().context("getrlimit(RLIMIT_MEMLOCK) failed")?;
    log::debug!("lock_memory: RLIMIT_MEMLOCK soft {soft} hard {hard}");
    if hard != RLIM_INFINITY {
        log::warn!(
            "harden: memory not locked: the hard RLIMIT_MEMLOCK is {hard} bytes; set LimitMEMLOCK=infinity in a user@.service drop-in to keep keys out of swap"
        );
        return Ok(MemoryLock::NotLocked { limit: hard });
    }
    if soft != RLIM_INFINITY {
        set(RLIM_INFINITY, RLIM_INFINITY).context("setrlimit(RLIMIT_MEMLOCK, unlimited) failed")?;
    }
    lock_all().context("mlockall(MCL_CURRENT | MCL_FUTURE | MCL_ONFAULT) failed")?;
    log::info!("harden: memory locked (mlockall)");
    Ok(MemoryLock::Locked)
}

/// What [`raise_open_file_limit_with`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenFileLimit {
    Raised {
        from: rlim_t,
        to: rlim_t,
    },
    AlreadyAtHard(rlim_t),
    /// Logged at warn; the daemon runs on with the old soft limit.
    NotRaised(String),
}

/// Raise the soft open-file limit to the hard limit, with the two system calls injected so the
/// failure path is testable. Never fails: a failure is logged at warn and returned.
pub fn raise_open_file_limit_with(
    get: impl FnOnce() -> nix::Result<(rlim_t, rlim_t)>,
    set: impl FnOnce(rlim_t, rlim_t) -> nix::Result<()>,
) -> OpenFileLimit {
    let (soft, hard) = match get() {
        Ok(limits) => limits,
        Err(e) => {
            log::warn!("harden: getrlimit(RLIMIT_NOFILE) failed: {e}; open-file limit left as is");
            return OpenFileLimit::NotRaised(format!("getrlimit(RLIMIT_NOFILE) failed: {e}"));
        }
    };
    if soft >= hard {
        log::debug!("harden: RLIMIT_NOFILE soft {soft} already at hard {hard}");
        return OpenFileLimit::AlreadyAtHard(soft);
    }
    match set(hard, hard) {
        Ok(()) => {
            log::debug!("harden: RLIMIT_NOFILE soft raised from {soft} to {hard}");
            OpenFileLimit::Raised { from: soft, to: hard }
        }
        Err(e) => {
            log::warn!(
                "harden: cannot raise RLIMIT_NOFILE soft {soft} to hard {hard}: {e}; a batch of about {soft} files will fail"
            );
            OpenFileLimit::NotRaised(format!("setrlimit(RLIMIT_NOFILE, {hard}, {hard}) failed: {e}"))
        }
    }
}

/// [`harden`] with the two system calls injected, so the failure path is testable.
pub fn harden_with(
    set_not_dumpable: impl FnOnce() -> nix::Result<()>,
    zero_core_limit: impl FnOnce() -> nix::Result<()>,
) -> Result<()> {
    set_not_dumpable().context("prctl(PR_SET_DUMPABLE, 0) failed")?;
    zero_core_limit().context("setrlimit(RLIMIT_CORE, 0) failed")?;
    log::debug!("harden: not dumpable, RLIMIT_CORE = 0");
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use nix::errno::Errno;
    use nix::sys::resource::getrlimit;

    use super::*;

    #[test]
    fn harden_sets_not_dumpable() {
        harden().unwrap();
        assert!(!prctl::get_dumpable().unwrap(), "PR_GET_DUMPABLE is not 0");
        assert_eq!(getrlimit(Resource::RLIMIT_CORE).unwrap(), (0, 0));
    }

    #[test]
    fn harden_raises_the_soft_open_file_limit_to_the_hard_limit() {
        // Start below the hard limit, as under systemd, or the test proves nothing.
        let (_, hard) = getrlimit(Resource::RLIMIT_NOFILE).unwrap();
        setrlimit(Resource::RLIMIT_NOFILE, hard.min(4096) - 1, hard).unwrap();
        harden().unwrap();
        let (soft, hard) = getrlimit(Resource::RLIMIT_NOFILE).unwrap();
        assert_eq!(soft, hard);
    }

    #[test]
    fn open_file_limit_is_raised_to_hard() {
        let mut set_to = None;
        let outcome = raise_open_file_limit_with(
            || Ok((1024, 524_288)),
            |soft, hard| {
                set_to = Some((soft, hard));
                Ok(())
            },
        );
        assert_eq!(
            outcome,
            OpenFileLimit::Raised {
                from: 1024,
                to: 524_288
            }
        );
        assert_eq!(set_to, Some((524_288, 524_288)));
    }

    #[test]
    fn open_file_limit_already_at_hard_is_left_alone() {
        let outcome = raise_open_file_limit_with(|| Ok((4096, 4096)), |_, _| panic!("must not set"));
        assert_eq!(outcome, OpenFileLimit::AlreadyAtHard(4096));
    }

    #[test]
    fn open_file_limit_failure_is_not_fatal() {
        let outcome = raise_open_file_limit_with(|| Ok((1024, 524_288)), |_, _| Err(Errno::EPERM));
        assert!(
            matches!(&outcome, OpenFileLimit::NotRaised(why) if why.contains("RLIMIT_NOFILE")),
            "{outcome:?}"
        );
        let outcome = raise_open_file_limit_with(|| Err(Errno::EINVAL), |_, _| panic!("must not set"));
        assert!(matches!(outcome, OpenFileLimit::NotRaised(_)), "{outcome:?}");
    }

    #[test]
    fn unlimited_memlock_raises_soft_and_locks() {
        let calls = std::cell::RefCell::new(Vec::new());
        let outcome = lock_memory_with(
            || Ok((8_388_608, RLIM_INFINITY)),
            |soft, hard| {
                calls.borrow_mut().push(format!("setrlimit {soft} {hard}"));
                Ok(())
            },
            || {
                calls.borrow_mut().push("mlockall".to_string());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(outcome, MemoryLock::Locked);
        assert_eq!(
            calls.into_inner(),
            [
                format!("setrlimit {RLIM_INFINITY} {RLIM_INFINITY}"),
                "mlockall".to_string()
            ]
        );
    }

    #[test]
    fn unlimited_soft_and_hard_memlock_locks_without_setrlimit() {
        let outcome = lock_memory_with(
            || Ok((RLIM_INFINITY, RLIM_INFINITY)),
            |_, _| panic!("must not set"),
            || Ok(()),
        )
        .unwrap();
        assert_eq!(outcome, MemoryLock::Locked);
    }

    #[test]
    fn finite_memlock_runs_unlocked_and_reports_the_hard_limit() {
        let outcome = lock_memory_with(
            || Ok((8_388_608, 8_388_608)),
            |_, _| panic!("must not set"),
            || panic!("must not mlockall"),
        )
        .unwrap();
        assert_eq!(outcome, MemoryLock::NotLocked { limit: 8_388_608 });
    }

    #[test]
    fn failing_mlockall_is_fatal() {
        let err = lock_memory_with(
            || Ok((RLIM_INFINITY, RLIM_INFINITY)),
            |_, _| Ok(()),
            || Err(Errno::ENOMEM),
        )
        .unwrap_err();
        assert!(err.to_string().contains("mlockall"), "{err}");
    }

    #[test]
    fn failing_memlock_getrlimit_or_setrlimit_is_fatal() {
        let err = lock_memory_with(|| Err(Errno::EINVAL), |_, _| Ok(()), || Ok(())).unwrap_err();
        assert!(err.to_string().contains("getrlimit(RLIMIT_MEMLOCK)"), "{err}");
        let err = lock_memory_with(|| Ok((0, RLIM_INFINITY)), |_, _| Err(Errno::EPERM), || Ok(())).unwrap_err();
        assert!(err.to_string().contains("setrlimit(RLIMIT_MEMLOCK"), "{err}");
    }

    #[test]
    fn prctl_failure_is_fatal() {
        let err = harden_with(|| Err(Errno::EPERM), || Ok(())).unwrap_err();
        assert!(err.to_string().contains("PR_SET_DUMPABLE"), "{err}");
    }

    #[test]
    fn rlimit_failure_is_fatal() {
        let err = harden_with(|| Ok(()), || Err(Errno::EPERM)).unwrap_err();
        assert!(err.to_string().contains("RLIMIT_CORE"), "{err}");
    }
}
