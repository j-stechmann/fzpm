// SPDX-License-Identifier: GPL-2.0-only

use std::fmt;
use std::fs::{self, File, OpenOptions};

use crate::error::AppError;

use super::{Mode, mode_dir};

#[cfg(unix)]
pub(crate) struct RootLock {
    file: Option<File>,
}

#[derive(Debug)]
pub(crate) enum LockError {
    Busy,
    Other(std::io::Error),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LockError::Busy => f.write_str("the cache lock is held by another process"),
            LockError::Other(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for LockError {}

impl From<LockError> for AppError {
    fn from(err: LockError) -> Self {
        AppError::new(format!("could not acquire the fzpm cache lock: {err}"))
    }
}

#[cfg(unix)]
impl RootLock {
    pub(crate) fn acquire(exclusive: bool) -> std::result::Result<Self, LockError> {
        Self::acquire_result(exclusive, false)
    }

    /// Try to take the exclusive lock without waiting. Used by `cache clear`
    /// so it reports an in-use cache instead of hanging behind a long refresh.
    pub(crate) fn try_exclusive() -> std::result::Result<Self, LockError> {
        Self::acquire_result(true, true)
    }

    fn acquire_result(exclusive: bool, nonblocking: bool) -> std::result::Result<Self, LockError> {
        use std::os::fd::AsRawFd;

        // Lock the cache directory itself. Its inode is the lock identity, so
        // a relative path, a symlink, a different TMPDIR or sudo all reach the
        // same lock without a predictable world-writable file.
        let cache = crate::util::cache_root();
        fs::create_dir_all(&cache).map_err(LockError::Other)?;
        let file = File::open(&cache).map_err(LockError::Other)?;
        match file.metadata() {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(LockError::Other(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("cache root {} is not a directory", cache.display()),
                )));
            }
            Err(err) => return Err(LockError::Other(err)),
        }
        let mut operation = if exclusive {
            libc::LOCK_EX
        } else {
            libc::LOCK_SH
        };
        if nonblocking {
            operation |= libc::LOCK_NB;
        }
        if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
            Ok(Self { file: Some(file) })
        } else {
            let err = std::io::Error::last_os_error();
            match err.raw_os_error() {
                Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN => {
                    Err(LockError::Busy)
                }
                _ => Err(LockError::Other(err)),
            }
        }
    }
}

#[cfg(not(unix))]
pub(crate) struct RootLock;

#[cfg(not(unix))]
impl RootLock {
    pub(crate) fn acquire(_exclusive: bool) -> std::result::Result<Self, LockError> {
        Ok(Self)
    }

    pub(crate) fn try_exclusive() -> std::result::Result<Self, LockError> {
        Ok(Self)
    }
}

impl RootLock {
    /// Acquire the shared root lock, warning and continuing without it when it
    /// cannot be taken.
    ///
    /// Locking is a best-effort serialization aid for operations that can still
    /// make progress unlocked. A read-only or unusual filesystem (for example
    /// one where `flock` is unsupported) must not make fzpm unusable; snapshot
    /// validation still catches an interleaved write.
    pub(crate) fn acquire_shared_or_warn(context: &str) -> Option<Self> {
        match Self::acquire(false) {
            Ok(lock) => Some(lock),
            Err(err) => {
                eprintln!(
                    "warning: could not acquire the fzpm cache lock ({err}); continuing without it ({context})"
                );
                None
            }
        }
    }
}

#[cfg(unix)]
impl Drop for RootLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;

        if let Some(file) = &self.file {
            let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

#[cfg(unix)]
pub(crate) struct ModeLock {
    file: Option<File>,
}

#[cfg(unix)]
impl ModeLock {
    pub(crate) fn acquire(mode: Mode, exclusive: bool) -> Self {
        use std::os::fd::AsRawFd;

        let dir = mode_dir(mode);
        if !exclusive && !dir.is_dir() {
            return Self { file: None };
        }
        if fs::create_dir_all(&dir).is_err() {
            return Self { file: None };
        }
        let Ok(file) = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join(".lock"))
        else {
            return Self { file: None };
        };
        let operation = if exclusive {
            libc::LOCK_EX
        } else {
            libc::LOCK_SH
        };
        // Best effort: a read-only or unusual filesystem must not make fzpm
        // unusable. Snapshot validation still catches an interleaved write.
        if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
            Self { file: Some(file) }
        } else {
            Self { file: None }
        }
    }
}

#[cfg(unix)]
impl Drop for ModeLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;

        if let Some(file) = &self.file {
            let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

#[cfg(not(unix))]
pub(crate) struct ModeLock;

#[cfg(not(unix))]
impl ModeLock {
    pub(crate) fn acquire(_mode: Mode, _exclusive: bool) -> Self {
        Self
    }
}
