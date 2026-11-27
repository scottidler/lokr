//! Process hardening at startup: not dumpable (no ptrace by other same-uid processes without
//! CAP_SYS_PTRACE, no core dump), and a core size limit of zero. sevenz-rust2 keeps unzeroed key
//! copies (`KEY_CACHE`, cloned `Password`s); these two calls keep them out of core dumps. Either
//! call failing is fatal: the daemon must not hold keys unhardened.

use eyre::{Context, Result};
use nix::sys::prctl;
use nix::sys::resource::{Resource, setrlimit};

/// Make this process non-dumpable and set `RLIMIT_CORE` to 0 (soft and hard).
pub fn harden() -> Result<()> {
    harden_with(|| prctl::set_dumpable(false), || setrlimit(Resource::RLIMIT_CORE, 0, 0))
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
