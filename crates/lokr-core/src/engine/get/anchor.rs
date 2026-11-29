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

/// A file or directory a `get` created, by entry-relative name and the `(device, inode)` it had
/// at creation: what a failed `get` removes, if it is still the same file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Made {
    pub(super) name: String,
    pub(super) dir: bool,
    pub(super) ident: Ident,
}

/// A file's `(device, inode)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Ident {
    pub(super) dev: u64,
    pub(super) ino: u64,
}

impl Ident {
    /// The identity of the open file `fd`.
    pub(super) fn of(fd: BorrowedFd<'_>) -> io::Result<Self> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `fd` is an open fd and `stat` points at writable memory sized for a `stat`.
        let rc = unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fstat` returned 0, so it filled `stat`.
        let stat = unsafe { stat.assume_init() };
        Ok(Self::from_stat(&stat))
    }

    /// The identity of `segment` under `parent`, not following a symlink.
    pub(super) fn at(parent: BorrowedFd<'_>, segment: &str) -> io::Result<Self> {
        let name = c_name(segment)?;
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `parent` is an open directory fd, `name` a NUL-terminated C string and `stat`
        // writable memory sized for a `stat`, all alive for the call.
        let rc = unsafe {
            libc::fstatat(
                parent.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fstatat` returned 0, so it filled `stat`.
        let stat = unsafe { stat.assume_init() };
        Ok(Self::from_stat(&stat))
    }

    fn from_stat(stat: &libc::stat) -> Self {
        Self {
            dev: stat.st_dev,
            ino: stat.st_ino,
        }
    }
}

/// What [`Anchor::remove`] did with a path a failed `get` made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Removal {
    Removed,
    /// Something else now has the name (an editor's atomic save, say): left in place.
    Replaced,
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
                let created = match mkdir_at(current.as_fd(), segment) {
                    Ok(()) => true,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
                    Err(e) => return Err(e),
                };
                current = open_dir_at(current.as_fd(), segment)?;
                if created {
                    made.push(Made {
                        name: walked.clone(),
                        dir: true,
                        ident: Ident::of(current.as_fd())?,
                    });
                }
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

    /// Remove the file or the empty directory `made`, walking to it without following a symlink,
    /// only while its name still holds the `(device, inode)` the `get` created: a file saved over
    /// it since is the user's and stays.
    pub(super) fn remove(&self, made: &Made) -> io::Result<Removal> {
        let (parent, leaf) = self.existing_parent_of(&made.name)?;
        if Ident::at(parent.as_fd(), leaf)? != made.ident {
            return Ok(Removal::Replaced);
        }
        let leaf = c_name(leaf)?;
        let flags = if made.dir { libc::AT_REMOVEDIR } else { 0 };
        // SAFETY: `parent` is an open directory fd and `leaf` a NUL-terminated C string, both alive
        // for the call.
        let rc = unsafe { libc::unlinkat(parent.as_raw_fd(), leaf.as_ptr(), flags) };
        if rc == 0 {
            Ok(Removal::Removed)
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
