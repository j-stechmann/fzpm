// SPDX-License-Identifier: GPL-2.0-only

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::error::AppError;

use super::{Mode, mode_dir};

/// How long a shared acquisition keeps retrying while the kernel reports
/// `ENOLCK` (no lock structures available) before reporting the error.
#[cfg(unix)]
const LOCK_RETRY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
#[cfg(unix)]
const LOCK_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(50);

/// The device reported when a path cannot be inspected. Lock support is a
/// filesystem property, so callers key their verdict by `st_dev` where it is
/// available and fall back to this sentinel otherwise.
const UNKNOWN_DEVICE: u64 = u64::MAX;

/// A filesystem device plus the cache root path that observed it.
///
/// `st_dev` identifies the filesystem, but the same device can be reached
/// through different mounts with different locking options. Including the
/// cache-root path keeps the verdict scoped to the mount location the process
/// actually uses; the path is only an over-approximation, so a second cache
/// root on the same device may retry once, which is harmless.
type LockKey = (u64, PathBuf);

/// Process-wide knowledge about which cache mount points support locking.
///
/// Once a shared acquisition for a `LockKey` fails because locking is
/// unsupported, later shared acquisitions for that key skip the syscall
/// entirely. `RootLock::try_exclusive` and `ModeLock` also skip; a blocking
/// exclusive `RootLock::acquire` still attempts the syscall and returns the
/// error. Nested callers (picker session, refresh writer, cache writes) must
/// not retry a doomed `flock` or print the same warning again. Other
/// filesystems and mount paths keep trying normally.
struct LockSupport {
    unsupported: Mutex<Vec<LockKey>>,
}

impl LockSupport {
    const fn new() -> Self {
        Self {
            unsupported: Mutex::new(Vec::new()),
        }
    }

    fn is_unsupported(&self, key: &LockKey) -> bool {
        self.unsupported
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(key)
    }

    /// Record that locking is unavailable for `key`. Returns true only for the
    /// caller that made the transition, so the diagnostic is emitted once per
    /// mount point.
    fn mark_unsupported(&self, key: &LockKey) -> bool {
        let mut unsupported = self
            .unsupported
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if unsupported.contains(key) {
            false
        } else {
            unsupported.push(key.clone());
            true
        }
    }
}

static LOCK_SUPPORT: LockSupport = LockSupport::new();

/// The filesystem device for `path`, or [`UNKNOWN_DEVICE`] when it cannot be
/// inspected. Lock support is a filesystem property, not a process property.
fn device_for(path: &Path) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(path)
            .map(|metadata| metadata.dev())
            .unwrap_or(UNKNOWN_DEVICE)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        UNKNOWN_DEVICE
    }
}

fn lock_key(path: &Path) -> LockKey {
    (device_for(path), path.to_path_buf())
}

/// Apply a blocking `flock`, retrying `ENOLCK` for a short window.
///
/// `ENOLCK` means the kernel could not allocate a lock structure right now.
/// That is temporary on every filesystem, so a blocking caller waits instead
/// of turning it into a permanent failure. A non-blocking caller must return
/// immediately.
#[cfg(unix)]
fn flock_with_retry(file: &File, operation: libc::c_int, nonblocking: bool) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;

    let started = std::time::Instant::now();
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOLCK) && !nonblocking {
            if started.elapsed() >= LOCK_RETRY_TIMEOUT {
                return Err(err);
            }
            std::thread::sleep(LOCK_RETRY_DELAY);
            continue;
        }
        return Err(err);
    }
}

fn mark_locking_unsupported(key: &LockKey, err: &LockError) {
    if LOCK_SUPPORT.mark_unsupported(key) {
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
    /// Acquire the root lock.
    ///
    /// A shared acquisition degrades to an unlocked guard, with one warning,
    /// when the filesystem reports that advisory locking is unsupported. An
    /// exclusive acquisition does not degrade; it returns the error (the
    /// non-blocking `try_exclusive` path used by `cache clear` does degrade).
    pub(crate) fn acquire(exclusive: bool) -> std::result::Result<Self, LockError> {
        let cache = crate::util::cache_root();
        let mut key = lock_key(&cache);
        // Once a filesystem has refused a shared lock with `ENOTSUP`, do not
        // retry it for every nested acquisition on that mount: the answer
        // cannot change within this process, and the diagnostic was already
        // emitted.
        if !exclusive && LOCK_SUPPORT.is_unsupported(&key) {
            return Ok(Self { file: None });
        }
        match Self::acquire_result(exclusive, false) {
            Ok(lock) => Ok(lock),
            Err(err) if !exclusive && err.is_unsupported() => {
                if key.0 == UNKNOWN_DEVICE {
                    key = lock_key(&cache);
                }
                mark_locking_unsupported(&key, &err);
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
    ///
    /// A filesystem that cannot support advisory locking degrades to an
    /// unlocked guard, exactly like the shared path of [`Self::acquire`]. Any
    /// other failure is returned: `cache clear` must not delete a cache while
    /// another process holds a lock that the filesystem does support.
    pub(crate) fn try_exclusive() -> std::result::Result<Self, LockError> {
        let cache = crate::util::cache_root();
        let mut key = lock_key(&cache);
        if LOCK_SUPPORT.is_unsupported(&key) {
            return Ok(Self { file: None });
        }
        match Self::acquire_result(true, true) {
            Ok(lock) => Ok(lock),
            Err(err) if err.is_unsupported() => {
                if key.0 == UNKNOWN_DEVICE {
                    key = lock_key(&cache);
                }
                mark_locking_unsupported(&key, &err);
                Ok(Self { file: None })
            }
            Err(err) => Err(err),
        }
    }

    fn acquire_result(exclusive: bool, nonblocking: bool) -> std::result::Result<Self, LockError> {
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
        match flock_with_retry(&file, operation, nonblocking) {
            Ok(()) => Ok(Self { file: Some(file) }),
            Err(err) => match err.raw_os_error() {
                Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN => {
                    Err(LockError::Busy)
                }
                _ => Err(LockError::Other(err)),
            },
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
    /// Acquire the shared root lock for an operation that must not overlap a
    /// `cache clear`.
    ///
    /// The shared acquisition degrades on a filesystem that cannot support
    /// advisory locking to an unlocked guard (with one warning). Any other
    /// failure is returned: callers must not continue unlocked on a filesystem
    /// that does support locking.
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
    /// Lock one mode's snapshot for a shared read or an exclusive write.
    ///
    /// The lock is a persistent `.lock` file inside the mode directory. Locking
    /// a dedicated inode rather than a data file is deliberate: the index,
    /// metadata and shard files are replaced by rename, so locking one of them
    /// would let a writer and a reader hold locks on different inodes. The lock
    /// file is never unlinked on unlock; it disappears only with the mode
    /// directory during `cache clear` (under the root exclusive lock).
    ///
    /// Readers open an existing `.lock` read-only, which works on read-only
    /// mounts. A missing mode directory for a shared read is not an error:
    /// there is no snapshot to read. If a reader must create `.lock` and the
    /// filesystem is read-only, it reads unlocked because no writer can exist
    /// there. Beyond that, the same rule as the root lock applies: a filesystem
    /// that cannot support locking degrades to an unlocked guard, while any
    /// other failure is returned.
    pub(crate) fn acquire(mode: Mode, exclusive: bool) -> std::result::Result<Self, LockError> {
        let dir = mode_dir(mode);
        if !exclusive && !dir.is_dir() {
            return Ok(Self { file: None });
        }
        fs::create_dir_all(&dir).map_err(LockError::Other)?;
        let key = lock_key(&crate::util::cache_root());
        if LOCK_SUPPORT.is_unsupported(&key) {
            return Ok(Self { file: None });
        }
        let path = dir.join(".lock");
        let file = if exclusive {
            OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&path)
                .map_err(LockError::Other)?
        } else {
            // Readers only need an existing lock file; opening it read-only
            // keeps a read-only cache usable even after it was populated.
            match OpenOptions::new().read(true).open(&path) {
                Ok(file) => file,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    match OpenOptions::new()
                        .create(true)
                        .truncate(false)
                        .read(true)
                        .write(true)
                        .open(&path)
                    {
                        Ok(file) => file,
                        // A read-only filesystem cannot have a concurrent
                        // writer (including one that could create `.lock`), so
                        // an unlocked shared read is safe there.
                        Err(err) if err.kind() == std::io::ErrorKind::ReadOnlyFilesystem => {
                            return Ok(Self { file: None });
                        }
                        Err(err) => return Err(LockError::Other(err)),
                    }
                }
                Err(err) => return Err(LockError::Other(err)),
            }
        };
        let operation = if exclusive {
            libc::LOCK_EX
        } else {
            libc::LOCK_SH
        };
        match flock_with_retry(&file, operation, false) {
            Ok(()) => Ok(Self { file: Some(file) }),
            Err(err) => {
                let error = LockError::Other(err);
                if error.is_unsupported() {
                    mark_locking_unsupported(&key, &error);
                    Ok(Self { file: None })
                } else {
                    Err(error)
                }
            }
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
    pub(crate) fn acquire(_mode: Mode, _exclusive: bool) -> std::result::Result<Self, LockError> {
        Ok(Self)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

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
    fn unsupported_locking_is_remembered_per_mount_and_reported_once() {
        let support = LockSupport::new();
        let first = (1, PathBuf::from("/cache/one"));
        let same_device_other_path = (1, PathBuf::from("/cache/two"));
        let other_device = (2, PathBuf::from("/cache/one"));

        assert!(!support.is_unsupported(&first));
        assert!(
            support.mark_unsupported(&first),
            "the first failure must warn"
        );
        assert!(support.is_unsupported(&first));
        assert!(
            !support.mark_unsupported(&first),
            "later failures for the same mount must stay silent and must not retry"
        );
        assert!(
            !support.is_unsupported(&same_device_other_path),
            "the same device at another mount path must keep trying"
        );
        assert!(
            !support.is_unsupported(&other_device),
            "a different device must keep trying"
        );
        assert!(support.mark_unsupported(&same_device_other_path));
        assert!(support.mark_unsupported(&other_device));
    }
}
