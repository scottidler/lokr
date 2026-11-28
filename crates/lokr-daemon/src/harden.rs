//! Process hardening at startup: not dumpable (no ptrace by other same-uid processes without
//! CAP_SYS_PTRACE, no core dump), and a core size limit of zero. sevenz-rust2 keeps unzeroed key
//! copies (`KEY_CACHE`, cloned `Password`s); these two calls keep them out of core dumps. Either
//! call failing is fatal: the daemon must not hold keys unhardened.
//!
//! Startup also raises the soft open-file limit to the hard one. An add or watch batch holds every
//! source open until its encode, and systemd's user manager starts services at a soft limit of 1024
//! (`DefaultLimitNOFILESoft`), so a batch of about 1,000 files would fail with EMFILE. That raise
//! failing is logged at warn and is not fatal: it limits batch size, not custody.

use eyre::{Context, Result};
use nix::sys::prctl;
use nix::sys::resource::{Resource, getrlimit, rlim_t, setrlimit};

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
