//! Who is on the other end of the socket. Production reads `SO_PEERCRED` through `nix` (std's
//! `peer_cred` is unstable on 1.99.1); the trait is the seam that lets a test play a foreign uid.

use std::io;
use std::os::fd::BorrowedFd;

use nix::sys::socket::{getsockopt, sockopt};

pub trait PeerCredentials: Send + Sync {
    /// The uid of the process on the other end of the connected unix socket `fd`.
    fn peer_uid(&self, fd: BorrowedFd<'_>) -> io::Result<u32>;
}

/// `getsockopt(SO_PEERCRED)`: the credentials the kernel recorded at `connect`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SoPeerCred;

impl PeerCredentials for SoPeerCred {
    fn peer_uid(&self, fd: BorrowedFd<'_>) -> io::Result<u32> {
        let creds = getsockopt(&fd, sockopt::PeerCredentials).map_err(io::Error::from)?;
        Ok(creds.uid())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    use super::*;

    #[test]
    fn so_peercred_reports_own_uid() {
        let (a, b) = UnixStream::pair().unwrap();
        let uid = SoPeerCred.peer_uid(a.as_fd()).unwrap();
        assert_eq!(uid, nix::unistd::getuid().as_raw());
        drop(b);
    }

    #[test]
    fn so_peercred_on_a_file_is_an_error() {
        let file = tempfile::tempfile().unwrap();
        assert!(SoPeerCred.peer_uid(file.as_fd()).is_err());
    }
}
