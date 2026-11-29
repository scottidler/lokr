//! Writes anchored to an open directory fd. Every path component below the anchor is opened with
//! `O_NOFOLLOW`, every file is created with `O_EXCL`: a symlink or a file swapped in after `get`'s
//! check can neither redirect a write nor be overwritten by one.

use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub(super) const FILE_MODE: libc::mode_t = 0o600;
pub(super) const DIR_MODE: libc::mode_t = 0o700;

/// A file or directory a `get` created, by entry-relative name: what a failed `get` removes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Made {
    pub(super) name: String,
    pub(super) dir: bool,
}

/// An output directory, held open.
#[derive(Debug)]
pub(super) struct Anchor {
    fd: OwnedFd,
}

impl Anchor {
    /// Open `dir`, which must be a directory and not a symlink.
    pub(super) fn open(dir: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(dir)?;
        Ok(Self { fd: file.into() })
    }

    /// The directory holding `name` (an entry name, `/`-separated), each missing directory on the
    /// way created `0700`. `made` gets the name of every directory this call created, parents
    /// first. Returns the parent's fd and the last segment.
    pub(super) fn parent_of<'a>(&self, name: &'a str, made: &mut Vec<Made>) -> io::Result<(OwnedFd, &'a str)> {
        let (dirs, leaf) = match name.rsplit_once('/') {
            Some((dirs, leaf)) => (Some(dirs), leaf),
            None => (None, name),
        };
        let mut current = self.fd.try_clone()?;
        if let Some(dirs) = dirs {
            let mut walked = String::new();
            for segment in dirs.split('/') {
                if !walked.is_empty() {
                    walked.push('/');
                }
                walked.push_str(segment);
                match mkdir_at(current.as_fd(), segment) {
                    Ok(()) => made.push(Made {
                        name: walked.clone(),
                        dir: true,
                    }),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
                current = open_dir_at(current.as_fd(), segment)?;
            }
        }
        Ok((current, leaf))
    }

    /// The directory holding `name`, without creating anything: for cleanup.
    fn existing_parent_of<'a>(&self, name: &'a str) -> io::Result<(OwnedFd, &'a str)> {
        let mut current = self.fd.try_clone()?;
        let Some((dirs, leaf)) = name.rsplit_once('/') else {
            return Ok((current, name));
        };
        for segment in dirs.split('/') {
            current = open_dir_at(current.as_fd(), segment)?;
        }
        Ok((current, leaf))
    }

    /// Remove the file or the empty directory `name`, walking to it without following a symlink.
    pub(super) fn remove(&self, name: &str, is_dir: bool) -> io::Result<()> {
        let (parent, leaf) = self.existing_parent_of(name)?;
        let leaf = c_name(leaf)?;
        let flags = if is_dir { libc::AT_REMOVEDIR } else { 0 };
        // SAFETY: `parent` is an open directory fd and `leaf` a NUL-terminated C string, both alive
        // for the call.
        let rc = unsafe { libc::unlinkat(parent.as_raw_fd(), leaf.as_ptr(), flags) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

fn c_name(segment: &str) -> io::Result<CString> {
    CString::new(segment).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

/// `mkdirat(parent, segment, 0700)`. `AlreadyExists` when anything has that name.
pub(super) fn mkdir_at(parent: BorrowedFd<'_>, segment: &str) -> io::Result<()> {
    let name = c_name(segment)?;
    // SAFETY: `parent` is an open directory fd and `name` a NUL-terminated C string, both alive for
    // the call.
    let rc = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), DIR_MODE) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Open the directory `segment` under `parent`; a symlink or a non-directory is an error.
fn open_dir_at(parent: BorrowedFd<'_>, segment: &str) -> io::Result<OwnedFd> {
    let name = c_name(segment)?;
    // SAFETY: `parent` is an open directory fd and `name` a NUL-terminated C string, both alive for
    // the call.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openat` returned a new fd that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Create the file `segment` under `parent`, `0600`, failing if anything has that name.
pub(super) fn create_at(parent: BorrowedFd<'_>, segment: &str) -> io::Result<File> {
    let name = c_name(segment)?;
    // SAFETY: `parent` is an open directory fd and `name` a NUL-terminated C string, both alive for
    // the call; the mode is passed as the variadic third argument `O_CREAT` requires.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            libc::c_uint::from(FILE_MODE),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openat` returned a new fd that nothing else owns.
    Ok(unsafe { File::from_raw_fd(fd) })
}
