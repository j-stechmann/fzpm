// SPDX-License-Identifier: GPL-2.0-only

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::Result;
use crate::util::ensure_parent;

use super::{CACHE_MARKER, Mode, RootLock, has_cache_data, load_meta, root, write_atomic_bytes};

static GENERATION_SEQ: AtomicU64 = AtomicU64::new(0);

const ACTION_PREFIX: &str = ".action-";

/// Marks a mutating action as in progress so cache snapshots written while it
/// runs cannot be treated as current, even if the process is interrupted.
pub struct ActionGuard {
    path: PathBuf,
    _root_lock: Option<RootLock>,
}

impl ActionGuard {
    pub fn begin() -> Result<Self> {
        let root_lock = RootLock::acquire_shared_or_warn("marking the cache action in progress");
        mark_cache_root()?;
        let pid = std::process::id();
        let path = root().join(format!("{ACTION_PREFIX}{pid}"));
        let start = process_start_time(pid)
            .map(|start| start.to_string())
            .unwrap_or_default();
        let tmp = root().join(format!("{ACTION_PREFIX}{pid}.tmp"));
        write_atomic_bytes(&tmp, &path, format!("{pid} {start}\n").as_bytes())?;
        Ok(Self {
            path,
            _root_lock: root_lock,
        })
    }
}

impl Drop for ActionGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(target_os = "linux")]
fn process_start_time(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(')')?.1;
    after_comm.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(not(target_os = "linux"))]
fn process_start_time(_pid: u32) -> Option<u64> {
    None
}

#[cfg(unix)]
pub(crate) fn process_is_alive(pid: u32) -> bool {
    if unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
        return true;
    }
    // EPERM means the process exists but belongs to another user.
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
pub(crate) fn process_is_alive(_pid: u32) -> bool {
    true
}

fn reap_action_marker(path: &Path) {
    // Bumping the generation makes any snapshot written under the dead
    // action's token stale, even if the marker is removed below.
    if bump_generation().is_ok() {
        let _ = fs::remove_file(path);
    }
}

pub fn reap_dead_action_markers() {
    let _ = action_in_progress();
}

pub(crate) fn action_in_progress() -> bool {
    let Ok(entries) = fs::read_dir(root()) else {
        return false;
    };
    let mut active = false;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(pid) = name
            .strip_prefix(ACTION_PREFIX)
            .and_then(|pid| pid.parse::<u32>().ok())
        else {
            continue;
        };
        // Markers are written atomically, so an unreadable or malformed file
        // cannot belong to a live writer. Remove it instead of disabling cache
        // freshness forever.
        let data = match fs::read_to_string(entry.path()) {
            Ok(data) => data,
            Err(_) => {
                if process_is_alive(pid) {
                    active = true;
                } else {
                    reap_action_marker(&entry.path());
                }
                continue;
            }
        };
        let mut fields = data.split_whitespace();
        let Some(recorded_pid) = fields.next().and_then(|pid| pid.parse::<u32>().ok()) else {
            if process_is_alive(pid) {
                active = true;
            } else {
                reap_action_marker(&entry.path());
            }
            continue;
        };
        if recorded_pid != pid {
            if process_is_alive(pid) {
                active = true;
            } else {
                reap_action_marker(&entry.path());
            }
            continue;
        }
        let start = fields.next().and_then(|start| start.parse::<u64>().ok());
        let alive = match start {
            // Where a start time is available, require both the PID and its
            // start time to match so a reused PID is not mistaken for a live
            // action.
            Some(start) => match process_start_time(pid) {
                Some(actual) => actual == start,
                None => process_is_alive(pid),
            },
            // Without a start time, fall back to process existence. This may
            // keep a stale marker after PID reuse, but never drops the
            // in-progress invariant.
            None => process_is_alive(pid),
        };
        if alive {
            active = true;
        } else {
            reap_action_marker(&entry.path());
        }
    }
    active
}

pub fn generation_path() -> PathBuf {
    root().join("generation")
}

/// Token identifying the last action boundary. It is bumped before and after
/// an action that attempts a command, and snapshots written while an action is
/// in progress carry a deliberately different token so they stay stale.
pub fn generation() -> String {
    fs::read_to_string(generation_path())
        .map(|value| value.trim().to_string())
        .unwrap_or_default()
}

/// Mark a version directory as belonging to fzpm before it is populated.
pub(crate) fn mark_cache_root() -> Result<()> {
    let marker = root().join(CACHE_MARKER);
    if marker.is_file() {
        return Ok(());
    }
    ensure_parent(&marker)?;
    if let Err(err) = fs::write(&marker, b"fzpm\n") {
        // Remove the just-created empty version root so a failed marker write
        // cannot leave an unrecognizable directory behind.
        let _ = fs::remove_dir(root());
        return Err(err.into());
    }
    Ok(())
}

/// Record that the system changed. Caches written before this call become
/// stale without being deleted, so pickers can still open instantly and then
/// replace their list with the fresh snapshot.
pub fn bump_generation() -> Result<String> {
    let _root_lock = RootLock::acquire_shared_or_warn("bumping the cache generation");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let token = format!(
        "{nanos}-{}-{}",
        std::process::id(),
        GENERATION_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    mark_cache_root()?;
    let final_path = generation_path();
    let tmp_path = final_path.with_extension(format!("tmp.{}", std::process::id()));
    ensure_parent(&final_path)?;
    write_atomic_bytes(&tmp_path, &final_path, token.as_bytes())?;
    Ok(token)
}

/// Whether the raw snapshot token predates the current generation.
///
/// This is deliberately independent of backend coverage: an action that started a command
/// invalidates rows from every backend, while a filtered refresh that preserved
/// some backends does not make a *failed* backend's rows predate the action.
/// [`crate::backend::Manager::is_stale`] adds the view-aware coverage rule on
/// top. An absent cache is not "stale"; callers check [`has_index`] for that.
pub fn generation_is_stale(mode: Mode) -> bool {
    if !has_cache_data(mode) {
        return false;
    }
    match load_meta(mode) {
        Some(meta) => meta.generation != generation(),
        None => true,
    }
}
