// SPDX-License-Identifier: GPL-2.0-only

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::cancel::{self, CancelToken};
use crate::util::{command_exists, run_capture_env, truncate};

use super::Pacman;

#[derive(Clone, Debug)]
pub(super) struct ScratchState {
    pub(super) dbpath: Option<PathBuf>,
    pub(super) note: String,
    /// A rootless refresh was attempted but failed, so the listing uses the
    /// system's existing sync databases.
    pub(super) metadata_failed: bool,
}

impl ScratchState {
    fn missing(note: impl Into<String>) -> Self {
        Self {
            dbpath: None,
            note: note.into(),
            metadata_failed: false,
        }
    }

    fn failed(note: impl Into<String>) -> Self {
        Self {
            dbpath: None,
            note: note.into(),
            metadata_failed: true,
        }
    }
}

/// All active sync databases. This is only used to look up metadata for the
/// names the package manager reports; no repository precedence is applied.
pub(super) fn sync_dbs_in(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dbs: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(".db") {
                return None;
            }
            let repo = name.trim_end_matches(".db").to_string();
            if repo.is_empty() {
                None
            } else {
                Some((repo, entry.path()))
            }
        })
        .collect();
    dbs.sort_by(|a, b| a.0.cmp(&b.0));
    dbs
}

fn sync_dir_has_dbs(dir: &Path) -> bool {
    !sync_dbs_in(&dir.join("sync")).is_empty()
}

/// Held while `checkupdates` runs. Concurrent fzpm instances share the same
/// scratch database; without this they all try to sync it, fail on pacman's
/// lock, and retry, multiplying mirror traffic.
struct ScratchLock {
    #[cfg(unix)]
    _file: File,
}

#[cfg(unix)]
fn lock_scratch(dir: &Path, cancel: &CancelToken) -> Result<ScratchLock, String> {
    use std::os::fd::AsRawFd;

    let path = dir.join("checkupdates.lock");
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let started = Instant::now();
    loop {
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(ScratchLock { _file: file });
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EWOULDBLOCK) {
            return Err(format!("cannot lock {}: {err}", path.display()));
        }
        if cancel.is_cancelled() {
            return Err("refresh cancelled".to_string());
        }
        // Do not hang forever behind a stuck instance. A legitimate
        // checkupdates should finish well inside this window.
        if started.elapsed() > Duration::from_secs(60) {
            return Err("timed out waiting for another fzpm checkupdates".to_string());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
fn try_lock_scratch(dir: &Path) -> Option<ScratchLock> {
    use std::os::fd::AsRawFd;

    let path = dir.join("checkupdates.lock");
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .ok()?;
    (unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0)
        .then_some(ScratchLock { _file: file })
}

#[cfg(not(unix))]
fn lock_scratch(_dir: &Path, _cancel: &CancelToken) -> Result<ScratchLock, String> {
    Ok(ScratchLock {})
}

#[cfg(not(unix))]
fn try_lock_scratch(_dir: &Path) -> Option<ScratchLock> {
    None
}

/// A held shared lock on the scratch database. Readers keep this alive while
/// the pacman child runs, so a concurrent re-sync cannot replace the DBs under
/// them.
pub struct ScratchDb {
    dir: PathBuf,
    #[cfg(unix)]
    _lock: Arc<File>,
    /// Best effort: held when the cache root supports locking. A filesystem
    /// without advisory locks must not make a usable scratch database
    /// unreadable, so the guard is optional.
    _root_lock: Option<crate::cache::RootLock>,
}

impl ScratchDb {
    pub fn path(&self) -> &Path {
        &self.dir
    }
}

#[cfg(not(unix))]
fn fresh_sync_db_path() -> Option<PathBuf> {
    let dir = crate::cache::pacman_sync_dir();
    (dir.join("fresh").is_file() && sync_dir_has_dbs(&dir)).then_some(dir)
}

/// The scratch database populated by the last successful `checkupdates` run,
/// if it is safe to use. Previews and detail lookups hold the returned guard so
/// the re-sync marker cannot be withdrawn underneath an in-flight reader.
pub fn fresh_sync_db(checkupdates_cmd: &str) -> Option<ScratchDb> {
    let dir = crate::cache::pacman_sync_dir();
    if !command_exists(checkupdates_cmd) || !dir.join("fresh").is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;

        let root_lock = crate::cache::RootLock::acquire(false).ok();
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("checkupdates.lock"))
            .ok()?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0 {
            return None;
        }
        if dir.join("fresh").is_file() && sync_dir_has_dbs(&dir) {
            return Some(ScratchDb {
                dir,
                _lock: Arc::new(lock),
                _root_lock: root_lock,
            });
        }
        None
    }
    #[cfg(not(unix))]
    {
        fresh_sync_db_path().map(|dir| ScratchDb {
            dir,
            _root_lock: crate::cache::RootLock::acquire(false).ok(),
        })
    }
}

impl Pacman {
    pub(super) fn sync_scratch(&self) -> ScratchState {
        let dir = crate::cache::pacman_sync_dir();
        let marker = dir.join("fresh");
        let cancel = cancel::current().unwrap_or_default();

        if !command_exists(&self.cfg.checkupdates_cmd) {
            clear_scratch_marker(&dir, &marker);
            return ScratchState::missing(
                "checkupdates (pacman-contrib) is not installed; using the local sync databases",
            );
        }
        // Mark before creating the scratch directory: a crash in this window
        // must not leave an unrecognizable version directory behind.
        let _ = crate::cache::mark_cache_root();
        if let Err(err) = std::fs::create_dir_all(&dir) {
            clear_scratch_marker(&dir, &marker);
            return ScratchState::failed(format!(
                "cannot create {}: {err}; using the local sync databases",
                dir.display()
            ));
        }

        // Several fzpm instances can share this scratch database. Hold a
        // cross-process lock so only one of them runs `checkupdates`; otherwise
        // they fight over pacman's lock and retry, multiplying mirror traffic.
        let _lock = match lock_scratch(&dir, &cancel) {
            Ok(lock) => lock,
            // Even a scratch database left by an earlier successful run is not
            // evidence that this refresh reached the network.
            Err(err) => {
                return ScratchState::failed(format!("{err}; using the local sync databases"));
            }
        };

        // Withdraw the marker while the scratch database is rewritten in
        // place, so previews and -Si lookups never trust a half-updated DB.
        if let Err(err) = std::fs::remove_file(&marker)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            return ScratchState::failed(format!(
                "cannot withdraw the scratch marker: {err}; using the local sync databases"
            ));
        }
        self.run_checkupdates(dir, &marker, &cancel)
    }

    fn run_checkupdates(&self, dir: PathBuf, marker: &Path, cancel: &CancelToken) -> ScratchState {
        let mut last_detail = String::new();
        let mut last_status = None;
        for attempt in 0..3 {
            if cancel.is_cancelled() {
                break;
            }
            let output = match run_capture_env(
                &self.cfg.checkupdates_cmd,
                &["--nocolor".to_string()],
                &[("CHECKUPDATES_DB", dir.display().to_string())],
            ) {
                Ok(output) => output,
                Err(err) => {
                    let _ = std::fs::remove_file(marker);
                    return ScratchState::failed(format!(
                        "checkupdates could not start: {err}; using the local sync databases"
                    ));
                }
            };
            let fresh = matches!(output.status.code(), Some(0) | Some(2)) && sync_dir_has_dbs(&dir);
            if fresh {
                // The marker is what previews and -Si lookups trust. It is
                // removed only if every attempt fails, so a failed refresh can
                // never leave a half-written scratch database looking fresh.
                if let Err(err) = std::fs::write(marker, b"ok\n") {
                    return ScratchState::failed(format!(
                        "checkupdates succeeded but the scratch marker could not be written: {err}; using the local sync databases"
                    ));
                }
                return ScratchState {
                    dbpath: Some(dir),
                    note: if output.status.code() == Some(2) {
                        "no updates (fresh via checkupdates)".to_string()
                    } else {
                        "fresh via checkupdates".to_string()
                    },
                    metadata_failed: false,
                };
            }
            last_detail = truncate(String::from_utf8_lossy(&output.stderr).trim(), 160);
            last_status = Some(output.status);
            if attempt < 2 && !cancel.is_cancelled() {
                std::thread::sleep(Duration::from_millis(200 * (attempt as u64 + 1)));
            }
        }

        let _ = std::fs::remove_file(marker);
        ScratchState::failed(checkupdates_failure_note(&last_detail, last_status))
    }
}

fn clear_scratch_marker(dir: &Path, marker: &Path) {
    if dir.is_dir()
        && let Some(_lock) = try_lock_scratch(dir)
    {
        let _ = std::fs::remove_file(marker);
    }
}

fn checkupdates_failure_note(detail: &str, status: Option<std::process::ExitStatus>) -> String {
    if !detail.is_empty() {
        format!("checkupdates failed: {detail}; using the local sync databases")
    } else if let Some(status) = status {
        format!("checkupdates failed ({status}); using the local sync databases")
    } else {
        "checkupdates produced no sync databases; using the local sync databases".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::pacman::{parse_desc, parse_info_stanzas};

    #[cfg(unix)]
    #[test]
    fn scratch_lock_serializes_waiters() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let in_use = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let dir = dir.path().to_path_buf();
            let in_use = in_use.clone();
            let maximum = maximum.clone();
            handles.push(std::thread::spawn(move || {
                let token = CancelToken::new();
                let _lock = lock_scratch(&dir, &token).expect("scratch lock");
                let current = in_use.fetch_add(1, Ordering::SeqCst) + 1;
                maximum.fetch_max(current, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(30));
                in_use.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(
            maximum.load(Ordering::SeqCst),
            1,
            "checkupdates lock holders overlapped"
        );
    }

    #[test]
    fn parses_desc() {
        let text = "%NAME%\nfoo\n\n%VERSION%\n1.0-1\n\n%DESC%\nA test package\n\n%DEPENDS%\nglibc\nlibfoo\n\n%CSIZE%\n123\n";
        let entry = parse_desc(text);
        assert_eq!(entry.get_one("NAME").as_deref(), Some("foo"));
        assert_eq!(entry.get_one("VERSION").as_deref(), Some("1.0-1"));
        assert_eq!(entry.get_all("DEPENDS"), vec!["glibc", "libfoo"]);
        assert_eq!(entry.get_u64("CSIZE"), 123);
    }

    #[test]
    fn multiple_repositories_keep_the_first_info_stanza() {
        let output = "Repository      : cachyos-extra-znver4\nName            : 0ad\nVersion         : 0.28.0-3.1\n\nRepository      : extra\nName            : 0ad\nVersion         : 0.28.0-3\n\n";
        let stanzas = parse_info_stanzas(output);
        assert_eq!(stanzas.len(), 2);
        assert_eq!(stanzas[0].1, "cachyos-extra-znver4");
        assert_eq!(stanzas[0].2, "0.28.0-3.1");
    }
}
