// SPDX-License-Identifier: GPL-2.0-only

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::AppError;

use super::{Mode, mode_dir};

/// How long a shared acquisition keeps retrying while the kernel reports
/// `ENOLCK` (no lock structures available) before reporting the error.
#[cfg(unix)]
const LOCK_RETRY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(unix)]
const LOCK_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(50);

/// Process-wide knowledge about whether the cache filesystem supports locking.
///
/// Once a shared acquisition fails because locking is unsupported, every later
/// acquisition skips the syscall entirely: the result cannot change, and nested
/// callers (picker session, refresh writer, cache writes) must not retry a
/// doomed `flock` or print the same warning again.
struct LockSupport {
    unsupported: AtomicBool,
}

impl LockSupport {
    const fn new() -> Self {
        Self {
            unsupported: AtomicBool::new(false),
        }
    }

    fn is_unsupported(&self) -> bool {
        self.unsupported.load(Ordering::Relaxed)
    }

    /// Record that locking is unavailable. Returns true only for the caller
    /// that made the transition, so the diagnostic is emitted once.
    fn mark_unsupported(&self) -> bool {
        !self.unsupported.swap(true, Ordering::Relaxed)
    }
}

static LOCK_SUPPORT: LockSupport = LockSupport::new();

fn warn_unavailable(err: &LockError, context: &str) {
    crate::output::warn_stderr(format!(
        "could not acquire the fzpm cache lock ({err}); continuing without it ({context})"
    ));
}

fn mark_locking_unsupported(err: &LockError) {
    if LOCK_SUPPORT.mark_unsupported() {
        crate::output::warn_stderr(format!(
            "the fzpm cache filesystem does not support locking ({err}); cache operations will continue unlocked"
        ));
    }
}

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

impl LockError {
    /// Whether the filesystem cannot support advisory locking at all, as
    /// opposed to a lock that is currently held, temporary resource
    /// exhaustion, or a real I/O failure.
    fn is_unsupported(&self) -> bool {
        let Self::Other(err) = self else {
            return false;
        };
        err.kind() == std::io::ErrorKind::Unsupported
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
        // Once the filesystem has refused a shared lock with `ENOTSUP`, do not
        // retry it for every nested acquisition: the answer cannot change
        // within this process, and the diagnostic was already emitted.
        if !exclusive && LOCK_SUPPORT.is_unsupported() {
            return Ok(Self { file: None });
        }
        match Self::acquire_result(exclusive, false) {
            Ok(lock) => Ok(lock),
            Err(err) if !exclusive && err.is_unsupported() => {
                mark_locking_unsupported(&err);
                Ok(Self { file: None })
            }
            // `ENOLCK` is ambiguous: it can be transient exhaustion on a local
            // filesystem, or a persistent condition on one without working
            // lock support. Do not turn it into a permanent "unsupported"
            // verdict; the caller waits, then reports the error.
            Err(err) => Err(err),
        }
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
        let started = std::time::Instant::now();
        loop {
            if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
                return Ok(Self { file: Some(file) });
            }
            let err = std::io::Error::last_os_error();
            match err.raw_os_error() {
                Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN => {
                    return Err(LockError::Busy);
                }
                // The kernel could not allocate a lock structure right now.
                // That is temporary, so wait for capacity instead of
                // degrading immediately. A blocking acquisition that still
                // cannot lock after the timeout reports the error; a
                // non-blocking one (`cache clear`) does not wait at all.
                Some(code) if code == libc::ENOLCK && !nonblocking => {
                    if started.elapsed() >= LOCK_RETRY_TIMEOUT {
                        return Err(LockError::Other(err));
                    }
                    std::thread::sleep(LOCK_RETRY_DELAY);
                }
                _ => return Err(LockError::Other(err)),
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
    /// make progress unlocked. `acquire` already degrades a filesystem that
    /// cannot lock to an unlocked guard and warns once; this helper adds the
    /// caller's context for failures that are not about lock support.
    pub(crate) fn acquire_shared_or_warn(context: &str) -> Option<Self> {
        match Self::acquire(false) {
            Ok(lock) => Some(lock),
            Err(err) => {
                warn_unavailable(&err, context);
                None
            }
        }
    }

    /// Acquire the shared root lock for an operation that must not overlap a
    /// `cache clear`.
    ///
    /// `acquire` already degrades a filesystem that cannot lock to an unlocked
    /// guard (with one warning); any other failure is returned so the caller
    /// keeps the operation's previous hard-error behavior.
    pub(crate) fn acquire_shared_checked() -> std::result::Result<Self, LockError> {
        Self::acquire(false)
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

#[cfg(test)]
mod tests {
    use super::{LockError, LockSupport};

    #[test]
    fn lock_errors_are_classified_by_whether_locking_can_be_retried() {
        assert!(!LockError::Busy.is_unsupported());
        assert!(
            LockError::Other(std::io::Error::from(std::io::ErrorKind::Unsupported))
                .is_unsupported()
        );
        assert!(
            !LockError::Other(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
                .is_unsupported()
        );
        // ENOLCK is temporary resource exhaustion: it is retried for a while,
        // then reported, but never classified as permanently unsupported.
        #[cfg(unix)]
        assert!(
            !LockError::Other(std::io::Error::from_raw_os_error(libc::ENOLCK)).is_unsupported()
        );
    }

    #[test]
    fn unsupported_locking_is_remembered_and_reported_once() {
        let support = LockSupport::new();
        assert!(!support.is_unsupported());
        assert!(support.mark_unsupported(), "the first failure must warn");
        assert!(support.is_unsupported());
        assert!(
            !support.mark_unsupported(),
            "later failures must stay silent and must not retry"
        );
    }
}
