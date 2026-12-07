// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};
use crate::model::{BackendStat, Package};
use crate::util::{cache_root, ensure_parent, fnv1a, now_secs};

pub const CACHE_VERSION: u32 = 11;
const SHARDS: u64 = 128;
const CACHE_MARKER: &str = ".fzpm-cache";

static GENERATION_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Available,
    Installed,
    Updates,
}

impl Mode {
    pub fn name(&self) -> &'static str {
        match self {
            Mode::Available => "available",
            Mode::Installed => "installed",
            Mode::Updates => "updates",
        }
    }

    /// Parse a canonical mode name (`available`, `installed`, `updates`).
    pub fn from_name(value: &str) -> Option<Self> {
        value.parse().ok()
    }

    /// Parse a `--mode` alias (`install`, `remove`, `update`, ...).
    ///
    /// `all` is handled by the caller because it expands to every mode.
    pub fn from_cli_alias(value: &str) -> Option<Self> {
        match value {
            "available" | "install" => Some(Mode::Available),
            "installed" | "remove" => Some(Mode::Installed),
            "updates" | "update" => Some(Mode::Updates),
            _ => None,
        }
    }

    pub fn all() -> [Mode; 3] {
        [Mode::Available, Mode::Installed, Mode::Updates]
    }
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl std::str::FromStr for Mode {
    type Err = ();

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "available" => Ok(Mode::Available),
            "installed" => Ok(Mode::Installed),
            "updates" => Ok(Mode::Updates),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShardInfo {
    pub name: String,
    pub bytes: u64,
    #[serde(default)]
    pub hash: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CacheMeta {
    pub version: u32,
    pub mode: String,
    pub updated_at: i64,
    pub count: usize,
    /// The generation this snapshot was built under. A mismatch with the
    /// current generation means a package manager changed the system after
    /// the snapshot was written.
    #[serde(default)]
    pub generation: String,
    #[serde(default)]
    pub backends: Vec<BackendStat>,
    /// The record shards that belong to this snapshot. A missing or differently
    /// sized shard means the records and metadata are not one coherent
    /// snapshot, so the cache must be rebuilt instead of silently returning a
    /// partial list.
    #[serde(default)]
    pub shards: Vec<ShardInfo>,
    /// Canonical digest of the index lines and of the record lines. The byte
    /// manifest catches truncation; the digests catch same-size corruption and
    /// an index that no longer describes the records.
    #[serde(default)]
    pub index_hash: u64,
    #[serde(default)]
    pub records_hash: u64,
}

#[derive(Clone, Debug)]
pub struct IndexEntry {
    /// The package name before the tab.
    pub name: String,
    /// The complete fzf input line: `name<TAB>key`.
    pub line: String,
    pub key: String,
}

pub fn root() -> PathBuf {
    cache_root().join(format!("v{CACHE_VERSION}"))
}

/// Scratch pacman database populated by `checkupdates` for this user.
/// The marker file `fresh` is written only after a successful sync, so
/// previews and detail lookups never trust a half-written or failed one.
pub fn pacman_sync_dir() -> PathBuf {
    root().join("pacman-sync")
}

pub fn mode_dir(mode: Mode) -> PathBuf {
    root().join(mode.name())
}

pub fn index_path(mode: Mode) -> PathBuf {
    mode_dir(mode).join("index.tsv")
}

pub fn records_dir(mode: Mode) -> PathBuf {
    mode_dir(mode).join("records")
}

pub fn meta_path(mode: Mode) -> PathBuf {
    mode_dir(mode).join("meta.json")
}

pub fn session_path() -> PathBuf {
    root().join(format!("session-{}.tsv", std::process::id()))
}

pub fn has_index(mode: Mode) -> bool {
    index_path(mode).is_file()
}

/// Whether the mode directory contains any fzpm cache data at all, even if it
/// is incomplete. Used to distinguish "no cache" from "present but invalid".
pub fn has_cache_data(mode: Mode) -> bool {
    if index_path(mode).is_file() || meta_path(mode).is_file() {
        return true;
    }
    fs::read_dir(records_dir(mode))
        .map(|entries| {
            entries.flatten().any(|entry| {
                entry
                    .path()
                    .extension()
                    .and_then(|extension| extension.to_str())
                    == Some("tsv")
            })
        })
        .unwrap_or(false)
}

const ACTION_PREFIX: &str = ".action-";

/// Marks a mutating action as in progress so cache snapshots written while it
/// runs cannot be treated as current, even if the process is interrupted.
pub struct ActionGuard {
    path: PathBuf,
    _root_lock: RootLock,
}

impl ActionGuard {
    pub fn begin() -> Result<Self> {
        let root_lock = RootLock::acquire(false);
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
fn process_is_alive(pid: u32) -> bool {
    if unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
        return true;
    }
    // EPERM means the process exists but belongs to another user.
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn process_is_alive(_pid: u32) -> bool {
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

fn action_in_progress() -> bool {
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

#[cfg(unix)]
pub(crate) struct RootLock {
    file: Option<File>,
}

pub(crate) enum LockError {
    Busy,
    Other(std::io::Error),
}

#[cfg(unix)]
impl RootLock {
    pub(crate) fn acquire(exclusive: bool) -> Self {
        match Self::acquire_result(exclusive, false) {
            Ok(lock) => lock,
            Err(_) => Self { file: None },
        }
    }

    /// Try to take the exclusive lock without waiting. Used by `cache clear`
    /// so it reports an in-use cache instead of hanging behind a long refresh.
    pub(crate) fn try_exclusive() -> std::result::Result<Self, LockError> {
        Self::acquire_result(true, true)
    }

    pub(crate) fn is_locked(&self) -> bool {
        self.file.is_some()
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
    pub(crate) fn acquire(_exclusive: bool) -> Self {
        Self
    }

    pub(crate) fn try_exclusive() -> std::result::Result<Self, LockError> {
        Ok(Self)
    }

    pub(crate) fn is_locked(&self) -> bool {
        true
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
struct ModeLock {
    file: Option<File>,
}

#[cfg(unix)]
impl ModeLock {
    fn acquire(mode: Mode, exclusive: bool) -> Self {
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
struct ModeLock;

#[cfg(not(unix))]
impl ModeLock {
    fn acquire(_mode: Mode, _exclusive: bool) -> Self {
        Self
    }
}

/// Record that the system changed. Caches written before this call become
/// stale without being deleted, so pickers can still open instantly and then
/// replace their list with the fresh snapshot.
pub fn bump_generation() -> Result<String> {
    let _root_lock = RootLock::acquire(false);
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

/// Whether the index, metadata and record shards are one coherent snapshot.
///
/// A crash or a concurrent writer can otherwise leave an index from one
/// snapshot with records from another. Such a cache must be rebuilt instead of
/// being trusted as a complete (or genuinely empty) answer.
pub fn is_coherent(mode: Mode) -> bool {
    let _lock = ModeLock::acquire(mode, false);
    is_coherent_unlocked(mode)
}

/// One locked read of the mutable snapshot state.
///
/// Callers that need the coherence verdict, the generation check and the
/// backend statistics must use this instead of combining separate reads: a
/// writer can otherwise change the files between those reads.
pub struct SnapshotState {
    pub has_data: bool,
    pub coherent: bool,
    pub generation_stale: bool,
    pub meta: Option<CacheMeta>,
    pub index: Vec<IndexEntry>,
}

pub struct SnapshotReport {
    pub has_data: bool,
    pub coherent: bool,
    pub generation_stale: bool,
    pub meta: Option<CacheMeta>,
}

/// Deep single-lock read used by `cache info`: also validates record hashes.
pub fn snapshot_report(mode: Mode) -> SnapshotReport {
    let _lock = ModeLock::acquire(mode, false);
    let meta = load_meta(mode);
    let index = load_index_unlocked(mode);
    let (packages, shards_valid) = match &meta {
        Some(meta) => load_packages_with_manifest(mode, Some(&meta.shards)),
        None => (Vec::new(), false),
    };
    let coherent = meta
        .as_ref()
        .is_some_and(|meta| shards_valid && parts_are_coherent(mode, meta, &index, &packages));
    let has_data = has_cache_data(mode);
    let current = generation();
    let generation_stale = if !has_data {
        false
    } else {
        meta.as_ref()
            .map(|meta| meta.generation != current)
            .unwrap_or(true)
    };
    SnapshotReport {
        has_data,
        coherent,
        generation_stale,
        meta,
    }
}

pub fn snapshot_state(mode: Mode) -> SnapshotState {
    let _lock = ModeLock::acquire(mode, false);
    let meta = load_meta(mode);
    let index = load_index_unlocked(mode);
    let coherent = meta
        .as_ref()
        .is_some_and(|meta| meta_is_coherent(mode, meta, &index));
    let has_data = has_cache_data(mode);
    let current = generation();
    let generation_stale = if !has_data {
        false
    } else {
        meta.as_ref()
            .map(|meta| meta.generation != current)
            .unwrap_or(true)
    };
    SnapshotState {
        has_data,
        coherent,
        generation_stale,
        meta,
        index,
    }
}

fn is_coherent_unlocked(mode: Mode) -> bool {
    let Some(meta) = load_meta(mode) else {
        return false;
    };
    meta_is_coherent(mode, &meta, &load_index_unlocked(mode))
}

fn meta_is_coherent(mode: Mode, meta: &CacheMeta, index: &[IndexEntry]) -> bool {
    if meta.count != index.len() || unique_key_count(index) != index.len() {
        return false;
    }
    let backend_total: usize = meta.backends.iter().map(|stat| stat.count).sum();
    if backend_total != meta.count {
        return false;
    }
    index_hash(index) == meta.index_hash && shard_manifest_matches(mode, &meta.shards)
}

fn index_hash(index: &[IndexEntry]) -> u64 {
    line_hash(index.iter().map(|entry| entry.line.clone()))
}

fn records_hash(packages: &[Package]) -> u64 {
    line_hash(packages.iter().map(Package::record_line))
}

fn line_hash(lines: impl Iterator<Item = String>) -> u64 {
    let mut lines: Vec<String> = lines.collect();
    lines.sort_unstable();
    fnv1a(&lines.join("\n"))
}

fn fnv1a_bytes(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn shard_lines_hash(lines: &[String]) -> u64 {
    let mut bytes = Vec::new();
    for line in lines {
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
    }
    fnv1a_bytes(&bytes)
}

fn unique_key_count(index: &[IndexEntry]) -> usize {
    index
        .iter()
        .map(|entry| entry.key.as_str())
        .collect::<HashSet<_>>()
        .len()
}

fn parts_are_coherent(
    mode: Mode,
    meta: &CacheMeta,
    index: &[IndexEntry],
    packages: &[Package],
) -> bool {
    if meta.count != index.len()
        || packages.len() != meta.count
        || unique_key_count(index) != index.len()
    {
        return false;
    }
    let backend_total: usize = meta.backends.iter().map(|stat| stat.count).sum();
    if backend_total != meta.count {
        return false;
    }
    if index_hash(index) != meta.index_hash || records_hash(packages) != meta.records_hash {
        return false;
    }
    let index_keys: HashSet<&str> = index.iter().map(|entry| entry.key.as_str()).collect();
    let package_keys: HashSet<&str> = packages.iter().map(|pkg| pkg.key.as_str()).collect();
    package_keys.len() == packages.len()
        && index_keys == package_keys
        && shard_manifest_matches(mode, &meta.shards)
}

/// Index-only validated read for picker startup. It checks the index digest,
/// count and shard manifest without parsing every record; per-shard lookup
/// validation protects previews and name resolution.
pub fn load_index_coherent(mode: Mode) -> Option<Vec<IndexEntry>> {
    let _lock = ModeLock::acquire(mode, false);
    let meta = load_meta(mode)?;
    let index = load_index_unlocked(mode);
    let backend_total: usize = meta.backends.iter().map(|stat| stat.count).sum();
    if meta.count != index.len()
        || backend_total != meta.count
        || unique_key_count(&index) != index.len()
        || index_hash(&index) != meta.index_hash
        || !shard_manifest_matches(mode, &meta.shards)
    {
        return None;
    }
    Some(index)
}

/// A validated snapshot read under one shared lock.
pub struct CoherentSnapshot {
    pub meta: CacheMeta,
    pub index: Vec<IndexEntry>,
    pub packages: Vec<Package>,
}

/// Read and validate the index and records together. Returns `None` for a
/// missing, partial, corrupt or concurrently changing snapshot.
pub fn load_coherent(mode: Mode) -> Option<CoherentSnapshot> {
    let _lock = ModeLock::acquire(mode, false);
    let meta = load_meta(mode)?;
    let index = load_index_unlocked(mode);
    let (packages, shards_valid) = load_packages_with_manifest(mode, Some(&meta.shards));
    if !shards_valid || !parts_are_coherent(mode, &meta, &index, &packages) {
        return None;
    }
    Some(CoherentSnapshot {
        meta,
        index,
        packages,
    })
}

fn shard_manifest_matches(mode: Mode, shards: &[ShardInfo]) -> bool {
    if shards.iter().any(|shard| shard.hash == 0) {
        return false;
    }
    let expected: BTreeMap<&str, u64> = shards
        .iter()
        .map(|shard| (shard.name.as_str(), shard.bytes))
        .collect();
    let dir = records_dir(mode);
    let Ok(entries) = fs::read_dir(&dir) else {
        return shards.is_empty();
    };
    let mut actual: BTreeMap<String, u64> = BTreeMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with(".tsv") {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            return false;
        };
        actual.insert(name, metadata.len());
    }
    actual.len() == expected.len()
        && actual
            .iter()
            .all(|(name, bytes)| expected.get(name.as_str()) == Some(bytes))
}

/// Packages from the update cache used to plan a full upgrade.
///
/// Stale rows predate an action that started a command and may name packages that are
/// already gone. Callers that display them must first check the manager-aware
/// freshness rule; the planner itself only uses rows from the backends it
/// handles.
pub(crate) fn cached_updates() -> Vec<Package> {
    let mut packages = load_coherent(Mode::Updates)
        .map(|snapshot| snapshot.packages)
        .unwrap_or_default();
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    packages
}

/// Merge a fresh snapshot with rows the refresh did not rebuild.
///
/// A `--backend` run only rebuilds the enabled backends, and a backend may be
/// unavailable or fail, but the cache file stores one snapshot for the whole
/// mode. Without this merge, writing the new snapshot would erase the other
/// managers' rows. `keep_failed` controls whether rows from backends that were
/// visited but failed are retained; `keep_unrefreshed` selects rows from
/// backends the refresh did not visit at all. The cache records failed
/// backends with their error and unvisited backends with a preserved
/// statistic, so neither counts as fresh when that backend is in the current
/// view.
///
/// Callers must already hold the exclusive mode lock so the read and write
/// describe one serialized snapshot.
fn merge_refresh_locked(
    mode: Mode,
    fresh: Vec<Package>,
    failed: &HashSet<String>,
    keep_failed: bool,
    keep_unrefreshed: impl Fn(&Package) -> bool,
) -> Vec<Package> {
    // Never re-sign unverified old rows. If the previous snapshot is corrupt
    // or mixed, preserve nothing rather than laundering it into a fresh cache.
    let old = load_meta(mode)
        .map(|meta| load_packages_with_manifest(mode, Some(&meta.shards)))
        .filter(|(_, valid)| *valid)
        .map(|(packages, _)| packages)
        .unwrap_or_default();
    let mut seen: HashSet<String> = fresh.iter().map(|pkg| pkg.key.clone()).collect();
    let mut packages = fresh;
    if keep_failed {
        for pkg in &old {
            if failed.contains(pkg.backend.as_str()) && seen.insert(pkg.key.clone()) {
                packages.push(pkg.clone());
            }
        }
    }
    for pkg in old {
        if keep_unrefreshed(&pkg) && seen.insert(pkg.key.clone()) {
            packages.push(pkg);
        }
    }
    packages
}

/// The result of atomically merging and writing a refresh.
pub(crate) struct RefreshedCache {
    pub packages: Vec<Package>,
    pub total: usize,
}

/// Serialize a refresh's read-merge-write cycle and persist the result.
///
/// Holding the mode lock across the merge prevents two concurrent refreshes
/// from interleaving shard removal and producing a mixed snapshot.
pub(crate) fn write_refreshed(
    mode: Mode,
    fresh: Vec<Package>,
    failed: &HashSet<String>,
    keep_failed: bool,
    keep_unrefreshed: impl Fn(&Package) -> bool,
    stats: &[BackendStat],
    generation: &str,
) -> Result<RefreshedCache> {
    let _root_lock = RootLock::acquire(false);
    mark_cache_root()?;
    let _lock = ModeLock::acquire(mode, true);
    let packages = merge_refresh_locked(mode, fresh, failed, keep_failed, keep_unrefreshed);
    let total = write_cache_at_locked(mode, &packages, stats, generation)?;
    Ok(RefreshedCache { packages, total })
}

/// The file used by fzf's `reload` action for this process.
pub fn snapshot_path() -> PathBuf {
    root().join(format!("snapshot-{}.tsv", std::process::id()))
}

/// Remove reload snapshots and temp files left behind by crashed or gone
/// processes. This runs synchronously at the start of a picker; it is not a
/// background task. One hour is far longer than any picker session needs them.
pub fn prune_snapshots() {
    prune_snapshots_in(&root());
}

fn prune_snapshots_in(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(3600))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let is_snapshot =
            name.starts_with("snapshot-") && (name.ends_with(".tsv") || name.contains(".tmp."));
        let is_session = name.starts_with("session-") && name.ends_with(".tsv");
        if !is_snapshot && !is_session {
            continue;
        }
        // A picker session can legitimately stay open for hours. Only prune it
        // after its owning process is gone; the hourly cutoff alone would
        // delete a live session index and break previews for the open picker.
        if is_session && session_owner_is_alive(&name) {
            continue;
        }
        if entry
            .metadata()
            .and_then(|meta| meta.modified())
            .map(|modified| modified < cutoff)
            .unwrap_or(false)
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn session_owner_is_alive(name: &str) -> bool {
    name.strip_prefix("session-")
        .and_then(|rest| rest.strip_suffix(".tsv"))
        .and_then(|pid| pid.parse::<u32>().ok())
        .is_some_and(process_is_alive)
}

/// Load an index only when the snapshot was built under the current
/// generation. Cross-mode ownership decisions use this so a stale installed
/// row cannot authorize an install/update after an action.
pub fn load_current_index(mode: Mode) -> Option<Vec<IndexEntry>> {
    let _lock = ModeLock::acquire(mode, false);
    let meta = load_meta(mode)?;
    let index = load_index_unlocked(mode);
    if meta.count != index.len() || index_hash(&index) != meta.index_hash {
        return None;
    }
    (meta.generation == generation()).then_some(index)
}

pub fn load_index(mode: Mode) -> Vec<IndexEntry> {
    let _lock = ModeLock::acquire(mode, false);
    let index = load_index_unlocked(mode);
    match load_meta(mode) {
        Some(meta) if meta.count == index.len() && index_hash(&index) == meta.index_hash => index,
        // A missing or mismatched index is not evidence of ownership.
        _ => Vec::new(),
    }
}

fn load_index_unlocked(mode: Mode) -> Vec<IndexEntry> {
    let path = index_path(mode);
    let Ok(file) = File::open(&path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    let mut entries = Vec::new();
    for line in reader.lines() {
        let Ok(line) = line else { break };
        if let Some(entry) = parse_index_line(&line) {
            entries.push(entry);
        }
    }
    entries
}

/// Parse one cache index line (`name<TAB>key`). Empty lines and lines without
/// a non-empty key are ignored, just like the on-disk loader.
pub fn parse_index_line(line: &str) -> Option<IndexEntry> {
    if line.is_empty() {
        return None;
    }
    let (name, key) = line.rsplit_once('\t')?;
    if key.is_empty() || name.is_empty() {
        return None;
    }
    Some(IndexEntry {
        name: name.to_string(),
        line: line.to_string(),
        key: key.to_string(),
    })
}

pub fn load_meta(mode: Mode) -> Option<CacheMeta> {
    let data = fs::read(meta_path(mode)).ok()?;
    let meta: CacheMeta = serde_json::from_slice(&data).ok()?;
    (meta.version == CACHE_VERSION && meta.mode == mode.name()).then_some(meta)
}

pub fn cache_age_seconds(mode: Mode) -> Option<i64> {
    let meta = load_meta(mode)?;
    Some(meta_age_seconds(meta.updated_at))
}

pub fn meta_age_seconds(updated_at: i64) -> i64 {
    (now_secs() - updated_at).max(0)
}

fn shard_for(key: &str) -> u64 {
    fnv1a(key) % SHARDS
}

/// Write a complete snapshot of `packages` as the cache for `mode`.
///
/// Every file is replaced atomically, the write is serialized with other
/// writers through a per-mode lock, and `meta.json` records the record-shard
/// manifest so readers can reject a mixed snapshot.
///
/// `generation` is the token observed when the refresh started. If a
/// action that started a command bumps the generation while the refresh is in flight, the
/// resulting snapshot is correctly treated as stale.
pub fn write_cache_at(
    mode: Mode,
    packages: &[Package],
    stats: &[BackendStat],
    generation: &str,
) -> Result<usize> {
    let _root_lock = RootLock::acquire(false);
    mark_cache_root()?;
    let _lock = ModeLock::acquire(mode, true);
    write_cache_at_locked(mode, packages, stats, generation)
}

fn write_cache_at_locked(
    mode: Mode,
    packages: &[Package],
    stats: &[BackendStat],
    generation: &str,
) -> Result<usize> {
    // A package identity is one row. Drop backend duplicates before writing so
    // the index/record digest invariant and the documented one-row contract
    // cannot disagree.
    let mut seen = HashSet::new();
    let unique: Vec<Package> = packages
        .iter()
        .filter(|pkg| seen.insert(pkg.key.clone()))
        .cloned()
        .collect();
    let packages = sorted_packages(&unique);
    let previous = load_meta(mode)
        .map(|meta| meta.backends)
        .unwrap_or_default();
    let mut stats = stats.to_vec();
    normalize_stats(&packages, &mut stats, &previous);
    mark_cache_root()?;
    let index_digest = line_hash(packages.iter().map(|pkg| pkg.index_line()));
    let records_digest = line_hash(packages.iter().map(|pkg| pkg.record_line()));
    let shards = write_records(mode, &packages)?;
    write_index(mode, &packages)?;
    let generation = if action_in_progress() {
        // A refresh that overlaps a mutating action must not be treated as
        // current after the action finishes.
        format!("{generation}:in-progress")
    } else {
        generation.to_string()
    };
    write_meta(
        mode,
        packages.len(),
        &stats,
        &generation,
        &shards,
        index_digest,
        records_digest,
    )?;
    Ok(packages.len())
}

/// Keep `CacheMeta.count` reconcilable with the per-backend statistics.
///
/// A refresh can preserve rows from backends it did not visit. Those rows are
/// still in the index and records, so they need a statistic of their own;
/// otherwise the total package count and the sum of the backend counts would
/// disagree. Preserved statistics are marked so they never count as fresh
/// coverage, and they keep the previous metadata flag so a filtered refresh
/// cannot make a skipped privileged refresh look current.
fn normalize_stats(packages: &[&Package], stats: &mut Vec<BackendStat>, previous: &[BackendStat]) {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for pkg in packages {
        *counts.entry(pkg.backend.as_str()).or_default() += 1;
    }
    let known: HashSet<String> = stats.iter().map(|stat| stat.backend.clone()).collect();
    for stat in stats.iter_mut() {
        stat.count = counts.get(stat.backend.as_str()).copied().unwrap_or(0);
    }
    for (backend, count) in &counts {
        if !known.contains(*backend) {
            let old = previous.iter().find(|stat| stat.backend == *backend);
            stats.push(preserved_stat(backend, *count, old));
        }
    }
    // Keep a zero-row statistic too: a filtered refresh must not lose the
    // knowledge that an unvisited backend's metadata was skipped or failed.
    for old in previous {
        if !known.contains(&old.backend) && !counts.contains_key(old.backend.as_str()) {
            stats.push(preserved_stat(&old.backend, 0, Some(old)));
        }
    }
}

fn preserved_stat(backend: &str, count: usize, previous: Option<&BackendStat>) -> BackendStat {
    let metadata_stale = previous.is_some_and(BackendStat::metadata_is_stale);
    let previous_error = previous.and_then(|stat| stat.error.clone());
    let note = if metadata_stale {
        previous
            .and_then(|stat| stat.note.clone())
            .or_else(|| Some("metadata not refreshed (needs sudo or failed)".to_string()))
    } else {
        Some("preserved from the previous snapshot; not refreshed".to_string())
    };
    BackendStat {
        backend: backend.to_string(),
        count,
        duration_ms: 0,
        // Keep the reason an unvisited backend failed; otherwise a filtered
        // refresh replaces a real error with a neutral preservation note.
        error: previous_error,
        note,
        preserved: true,
        metadata_stale,
    }
}

/// Persist package records sharded by key. The caller has already
/// deduplicated package identities; this function only writes the bytes and
/// their manifest.
fn write_records(mode: Mode, packages: &[&Package]) -> Result<Vec<ShardInfo>> {
    let records_dir = records_dir(mode);
    fs::create_dir_all(&records_dir)?;

    let mut shard_lines: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    for pkg in packages {
        shard_lines
            .entry(shard_for(&pkg.key))
            .or_default()
            .push(pkg.record_line());
    }

    // Shards are independent files. Write them concurrently but report the
    // first error in shard order, so a failure is deterministic.
    let shards: Vec<(u64, Vec<String>)> = shard_lines.into_iter().collect();
    let results = crate::util::parallel_map(&shards, |(shard, lines)| {
        let final_path = records_dir.join(format!("{:03}.tsv", shard));
        let tmp_path = records_dir.join(format!(".{:03}.tsv.{}.tmp", shard, std::process::id()));
        write_lines_atomic(&tmp_path, &final_path, lines)
    });

    let mut written = Vec::new();
    let mut manifest = Vec::with_capacity(shards.len());
    for (index, result) in results.into_iter().enumerate() {
        result?;
        let name = format!("{:03}.tsv", shards[index].0);
        let bytes = fs::metadata(records_dir.join(&name))?.len();
        manifest.push(ShardInfo {
            name: name.clone(),
            bytes,
            hash: shard_lines_hash(&shards[index].1),
        });
        written.push(name);
    }
    // Remove stale shards from a previous, larger snapshot.
    if let Ok(entries) = fs::read_dir(&records_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".tsv") && !written.contains(&name) {
                let _ = fs::remove_file(entry.path());
            }
            if name.ends_with(".tmp") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Ok(manifest)
}

/// Write the visible fzf index (`name<TAB>key`) in display order.
fn write_index(mode: Mode, packages: &[&Package]) -> Result<()> {
    let dir = mode_dir(mode);
    let index_lines: Vec<String> = packages.iter().map(|pkg| pkg.index_line()).collect();
    let index_tmp = dir.join(format!(".index.tsv.{}.tmp", std::process::id()));
    write_lines_atomic(&index_tmp, &index_path(mode), &index_lines)
}

fn write_meta(
    mode: Mode,
    count: usize,
    stats: &[BackendStat],
    generation: &str,
    shards: &[ShardInfo],
    index_hash: u64,
    records_hash: u64,
) -> Result<()> {
    let meta = CacheMeta {
        version: CACHE_VERSION,
        mode: mode.name().to_string(),
        updated_at: now_secs(),
        count,
        generation: generation.to_string(),
        backends: stats.to_vec(),
        shards: shards.to_vec(),
        index_hash,
        records_hash,
    };
    let dir = mode_dir(mode);
    let meta_tmp = dir.join(format!(".meta.json.{}.tmp", std::process::id()));
    write_atomic_bytes(
        &meta_tmp,
        &meta_path(mode),
        serde_json::to_vec_pretty(&meta)
            .unwrap_or_default()
            .as_slice(),
    )
}

fn sorted_packages(packages: &[Package]) -> Vec<&Package> {
    let mut sorted: Vec<&Package> = packages.iter().collect();
    sorted.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.version.cmp(&b.version))
            .then_with(|| a.backend.cmp(&b.backend))
            .then_with(|| a.repo.cmp(&b.repo))
            .then_with(|| a.key.cmp(&b.key))
    });
    sorted
}

/// Index lines for a fresh snapshot, in the same order as the cache index.
/// `include_all` prepends the synthetic `ALL` row used by the update picker,
/// but only when there is at least one update to apply.
pub fn snapshot_lines(packages: &[Package], include_all: bool) -> Vec<String> {
    let sorted = sorted_packages(packages);
    let include_all = include_all && !sorted.is_empty();
    let mut lines = Vec::with_capacity(sorted.len() + usize::from(include_all));
    if include_all {
        lines.push(Package::all_marker().index_line());
    }
    lines.extend(sorted.iter().map(|pkg| pkg.index_line()));
    lines
}

/// Write a ready-to-`cat` snapshot atomically for fzf's `reload` action.
pub fn write_snapshot(path: &Path, lines: &[String]) -> Result<()> {
    let _root_lock = RootLock::acquire(false);
    mark_cache_root()?;
    let tmp_path = path.with_extension(format!("tmp.{}", std::process::id()));
    write_lines_atomic(&tmp_path, path, lines)
}

fn create_temp_file(tmp: &Path) -> Result<(File, PathBuf)> {
    for attempt in 0..16 {
        let candidate = if attempt == 0 {
            tmp.to_path_buf()
        } else {
            PathBuf::from(format!("{}.{attempt}", tmp.display()))
        };
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((file, candidate)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Err(AppError::new(format!(
        "could not create a temporary file beside {}",
        tmp.display()
    )))
}

fn write_lines_atomic(tmp: &Path, final_path: &Path, lines: &[String]) -> Result<()> {
    let (file, tmp_path) = create_temp_file(tmp)?;
    let mut writer = BufWriter::new(file);
    for line in lines {
        writer.write_all(line.as_bytes())?;
        writer.write_all(b"\n")?;
    }
    writer.flush()?;
    drop(writer);
    fs::rename(tmp_path, final_path)?;
    Ok(())
}

fn write_atomic_bytes(tmp: &Path, final_path: &Path, bytes: &[u8]) -> Result<()> {
    let (mut file, tmp_path) = create_temp_file(tmp)?;
    file.write_all(bytes)?;
    file.flush()?;
    drop(file);
    fs::rename(tmp_path, final_path)?;
    Ok(())
}

/// Load every record for a mode. Used by non-interactive list/search and by
/// the "ALL" update flow; the updates cache is small, the available cache is
/// larger but still only a few tens of megabytes.
pub fn load_packages(mode: Mode) -> Vec<Package> {
    let _lock = ModeLock::acquire(mode, false);
    load_packages_unlocked(mode)
}

fn load_packages_unlocked(mode: Mode) -> Vec<Package> {
    load_packages_with_manifest(mode, None).0
}

fn load_packages_with_manifest(mode: Mode, manifest: Option<&[ShardInfo]>) -> (Vec<Package>, bool) {
    let dir = records_dir(mode);
    let Ok(entries) = fs::read_dir(&dir) else {
        return (Vec::new(), manifest.is_none_or(<[ShardInfo]>::is_empty));
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("tsv"))
        .collect();
    paths.sort();
    let expected: BTreeMap<&str, (u64, u64)> = manifest
        .unwrap_or_default()
        .iter()
        .map(|shard| (shard.name.as_str(), (shard.bytes, shard.hash)))
        .collect();

    // Shards are independent; read them concurrently and concatenate in shard
    // order so the result does not depend on which read finishes first.
    let chunks = crate::util::parallel_map(&paths, |path| {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let Ok(bytes) = fs::read(path) else {
            return (Vec::new(), false);
        };
        let mut valid = true;
        if manifest.is_some() {
            valid = expected.get(name).is_some_and(|(size, hash)| {
                *size == bytes.len() as u64 && *hash == fnv1a_bytes(&bytes)
            });
        }
        let packages = String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(Package::from_record)
            .collect();
        (packages, valid)
    });
    let mut valid = chunks.iter().all(|(_, valid)| *valid);
    if let Some(manifest) = manifest
        && paths.len() != manifest.len()
    {
        valid = false;
    }
    let mut packages: Vec<Package> = chunks
        .into_iter()
        .flat_map(|(packages, _)| packages)
        .collect();
    packages.sort_by_key(|a| a.name.to_lowercase());
    (packages, valid)
}

/// One coherent read of the update snapshot for the full-upgrade table.
pub struct UpdateSnapshot {
    pub meta: CacheMeta,
    pub packages: Vec<Package>,
    pub generation: String,
}

/// Read the update metadata, generation token and records under one shared
/// lock so the table and its warnings describe the same snapshot.
pub fn load_update_snapshot() -> Option<UpdateSnapshot> {
    let _lock = ModeLock::acquire(Mode::Updates, false);
    let meta = load_meta(Mode::Updates)?;
    let index = load_index_unlocked(Mode::Updates);
    let (mut packages, shards_valid) =
        load_packages_with_manifest(Mode::Updates, Some(&meta.shards));
    if !shards_valid || !parts_are_coherent(Mode::Updates, &meta, &index, &packages) {
        return None;
    }
    let generation = generation();
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    Some(UpdateSnapshot {
        meta,
        packages,
        generation,
    })
}

/// Look up a single record, preferring the live session index (entries that
/// arrived after fzf was launched) and then the persisted shard store.
pub fn lookup(key: &str) -> Option<Package> {
    if let Ok(path) = std::env::var("FZPM_SESSION_INDEX")
        && let Some(pkg) = find_in_file(Path::new(&path), key)
    {
        return Some(pkg);
    }
    let session = session_path();
    if let Some(pkg) = find_in_file(&session, key) {
        return Some(pkg);
    }
    for mode in Mode::all() {
        if let Some(pkg) = find_in_verified_shard(mode, key) {
            return Some(pkg);
        }
    }
    None
}

pub fn lookup_in_mode(mode: Mode, key: &str) -> Option<Package> {
    if let Ok(path) = std::env::var("FZPM_SESSION_INDEX")
        && let Some(pkg) = find_in_file(Path::new(&path), key)
    {
        return Some(pkg);
    }
    find_in_verified_shard(mode, key)
}

/// Look up a key in one shard only after checking that the shard still matches
/// the hash recorded in the snapshot metadata. A same-size edited record is
/// therefore never trusted for previews or explicit-name resolution.
fn find_in_verified_shard(mode: Mode, key: &str) -> Option<Package> {
    let _lock = ModeLock::acquire(mode, false);
    let name = format!("{:03}.tsv", shard_for(key));
    let meta = load_meta(mode)?;
    let shard = meta.shards.iter().find(|shard| shard.name == name)?;
    let bytes = fs::read(records_dir(mode).join(&name)).ok()?;
    if fnv1a_bytes(&bytes) != shard.hash {
        return None;
    }
    find_in_text(&String::from_utf8_lossy(&bytes), key)
}

fn find_in_text(text: &str, key: &str) -> Option<Package> {
    for line in text.lines() {
        let first = line.split_once('\t').map(|(f, _)| f).unwrap_or(line);
        if first == key
            && let Some(pkg) = Package::from_record(line)
        {
            return Some(pkg);
        }
    }
    None
}

fn find_in_file(path: &Path, key: &str) -> Option<Package> {
    let file = File::open(path).ok()?;
    for line in BufReader::new(file)
        .lines()
        .map_while(std::result::Result::ok)
    {
        let first = line.split_once('\t').map(|(f, _)| f).unwrap_or(&line);
        if first == key
            && let Some(pkg) = Package::from_record(&line)
        {
            return Some(pkg);
        }
    }
    None
}

/// Append a full record to the live session index so that the preview
/// subprocess can render items that arrived after the cache was loaded.
pub fn append_session(file: &mut File, pkg: &Package) -> Result<()> {
    writeln!(file, "{}", pkg.record_line())?;
    file.flush()?;
    Ok(())
}

pub fn create_session_file() -> Result<(PathBuf, File)> {
    let _root_lock = RootLock::acquire(false);
    let path = session_path();
    mark_cache_root()?;
    crate::util::ensure_parent(&path)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&path)?;
    Ok((path, file))
}

pub fn remove_session_file(path: &Path) {
    let _ = fs::remove_file(path);
}

/// Validate without deleting, for `--dry-run cache clear`.
pub fn clear_check() -> Result<()> {
    let cache_root = crate::util::cache_root();
    match fs::metadata(&cache_root) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
        Ok(meta) if !meta.is_dir() => {
            return Err(AppError::new(format!(
                "cache root {} is not a directory",
                cache_root.display()
            )));
        }
        Ok(_) => {}
    }
    match RootLock::try_exclusive() {
        Ok(_lock) => Ok(()),
        Err(LockError::Busy) => Err(AppError::new(
            "the cache is in use by another fzpm process; retry after it finishes",
        )),
        Err(LockError::Other(err)) => Err(AppError::new(format!(
            "could not acquire the fzpm cache lock: {err}"
        ))),
    }
}

pub struct ClearOutcome {
    pub removed: usize,
    pub failures: Vec<String>,
}

pub fn clear() -> Result<ClearOutcome> {
    let cache_root = crate::util::cache_root();
    match fs::metadata(&cache_root) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ClearOutcome {
                removed: 0,
                failures: Vec::new(),
            });
        }
        Err(err) => return Err(err.into()),
        Ok(meta) if !meta.is_dir() => {
            return Err(AppError::new(format!(
                "cache root {} is not a directory",
                cache_root.display()
            )));
        }
        Ok(_) => {}
    }
    let _root_lock = match RootLock::try_exclusive() {
        Ok(lock) => lock,
        Err(LockError::Busy) => {
            return Err(AppError::new(
                "the cache is in use by another fzpm process; retry after it finishes",
            ));
        }
        Err(LockError::Other(err)) => {
            return Err(AppError::new(format!(
                "could not acquire the fzpm cache lock: {err}"
            )));
        }
    };
    // Remove every fzpm version directory, including snapshots left by an
    // older cache format. A version-shaped directory is only touched when it
    // carries fzpm's marker or recognizable cache contents, so pointing
    // FZPM_CACHE_DIR at a shared directory does not delete unrelated data.
    let entries = match fs::read_dir(&cache_root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ClearOutcome {
                removed: 0,
                failures: Vec::new(),
            });
        }
        Err(err) => return Err(err.into()),
    };
    let pending_path = cache_root.join(".clear-pending");
    let pending: Vec<PathBuf> = fs::read_to_string(&pending_path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| pending_path_from_line(&cache_root, line))
        .collect();
    let mut candidates = pending;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        let version_dir = name
            .strip_prefix('v')
            .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()));
        if !version_dir {
            continue;
        }
        let path = entry.path();
        if !path.is_dir() || !looks_like_cache_dir(&path) {
            continue;
        }
        candidates.push(path);
    }
    candidates.sort();
    candidates.dedup();
    let mut outcome = ClearOutcome {
        removed: 0,
        failures: Vec::new(),
    };
    let mut failed_paths = Vec::new();
    for path in candidates {
        match fs::remove_dir_all(&path) {
            Ok(()) => outcome.removed += 1,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => outcome.removed += 1,
            Err(err) => {
                outcome.failures.push(format!(
                    "cannot clear {}: {err}; check permissions and retry",
                    path.display()
                ));
                failed_paths.push(path);
            }
        }
    }
    if failed_paths.is_empty() {
        let _ = fs::remove_file(&pending_path);
    } else {
        let lines: Vec<String> = failed_paths.iter().map(|path| pending_line(path)).collect();
        let tmp = cache_root.join(".clear-pending.tmp");
        let _ = write_atomic_bytes(&tmp, &pending_path, (lines.join("\n") + "\n").as_bytes());
    }
    Ok(outcome)
}

/// Whether a version-shaped directory is recognizably fzpm's.
///
/// Generic child names such as `available` are not enough: a shared
/// `FZPM_CACHE_DIR` could contain unrelated data with those names. Require the
/// marker written by current versions or a `meta.json` with a numeric version
/// and one of fzpm's modes.
fn pending_line(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(metadata) = fs::metadata(path) {
            return format!("{name}\t{}\t{}", metadata.dev(), metadata.ino());
        }
    }
    name
}

fn pending_path_from_line(cache_root: &Path, line: &str) -> Option<PathBuf> {
    let mut fields = line.split('\t');
    let name = fields.next()?;
    let version_dir = name
        .strip_prefix('v')
        .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()));
    if !version_dir || name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return None;
    }
    let path = cache_root.join(name);
    let metadata = fs::metadata(&path).ok()?;
    if !metadata.is_dir() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (fields.next(), fields.next()) {
            (Some(dev), Some(ino)) => {
                if dev.parse::<u64>().ok() != Some(metadata.dev())
                    || ino.parse::<u64>().ok() != Some(metadata.ino())
                {
                    return None;
                }
            }
            // Legacy/name-only pending entries have no fingerprint; fall back
            // to the normal content recognition instead of trusting the name.
            _ if !looks_like_cache_dir(&path) => return None,
            _ => {}
        }
    }
    #[cfg(not(unix))]
    if !looks_like_cache_dir(&path) {
        return None;
    }
    Some(path)
}

fn looks_like_cache_dir(path: &Path) -> bool {
    if path.join(CACHE_MARKER).is_file() {
        return true;
    }
    let scratch = path.join("pacman-sync");
    if scratch.join("fresh").is_file()
        || scratch.join("sync").is_dir()
        || scratch.join("checkupdates.lock").is_file()
    {
        return true;
    }
    Mode::all().iter().any(|mode| {
        let dir = path.join(mode.name());
        mode_meta_is_valid(&dir.join("meta.json"), mode)
            || index_looks_like_fzpm(&dir.join("index.tsv"))
            || records_look_like_fzpm(&dir.join("records"))
    })
}

fn index_looks_like_fzpm(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return false;
    };
    let mut saw_line = false;
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let Some(entry) = parse_index_line(line) else {
            return false;
        };
        if entry.key.matches(':').count() < 3 {
            return false;
        }
        let Some((prefix, _)) = entry.key.split_once(':') else {
            return false;
        };
        if crate::model::BackendId::parse(prefix)
            .filter(crate::model::BackendId::is_builtin)
            .is_none()
        {
            return false;
        }
        saw_line = true;
    }
    saw_line
}

fn records_look_like_fzpm(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("tsv") {
            return false;
        }
        let Ok(text) = fs::read_to_string(path) else {
            return false;
        };
        text.lines()
            .find(|line| !line.trim().is_empty())
            .is_some_and(|line| {
                Package::from_record(line).is_some_and(|pkg| pkg.backend.is_builtin())
            })
    })
}

fn mode_meta_is_valid(path: &Path, mode: &Mode) -> bool {
    let Ok(data) = fs::read(path) else {
        return false;
    };
    let Ok(meta) = serde_json::from_slice::<serde_json::Value>(&data) else {
        return false;
    };
    meta.get("version")
        .and_then(serde_json::Value::as_u64)
        .is_some()
        && meta
            .get("mode")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|value| value == mode.name())
        && meta.get("updated_at").is_some()
        && meta
            .get("count")
            .and_then(serde_json::Value::as_u64)
            .is_some()
        && meta
            .get("generation")
            .is_some_and(serde_json::Value::is_string)
        && meta
            .get("backends")
            .is_some_and(serde_json::Value::is_array)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BackendId, Status};
    use std::sync::Mutex;

    // Cache tests share the process environment (FZPM_CACHE_DIR,
    // FZPM_SESSION_INDEX), so serialize the ones that mutate it.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn pkg(name: &str, repo: &str) -> Package {
        let mut p = Package::new(BackendId::Pacman, repo, "", name, "1.0-1");
        p.description = format!("{name} description");
        p.status = Status::Available;
        p
    }

    #[test]
    fn mode_names_and_aliases_roundtrip() {
        for mode in Mode::all() {
            assert_eq!(Mode::from_name(mode.name()), Some(mode));
            assert_eq!(mode.to_string(), mode.name());
        }
        assert_eq!(Mode::from_cli_alias("install"), Some(Mode::Available));
        assert_eq!(Mode::from_cli_alias("remove"), Some(Mode::Installed));
        assert_eq!(Mode::from_cli_alias("update"), Some(Mode::Updates));
        assert_eq!(Mode::from_cli_alias("all"), None);
        assert_eq!(Mode::from_name("nope"), None);
    }

    #[test]
    fn cache_write_and_read() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("FZPM_CACHE_DIR", dir.path());
        }
        let packages = vec![
            pkg("alpha", "core"),
            pkg("alpha", "extra"),
            pkg("beta", "extra"),
        ];
        let count = write_cache_at(Mode::Available, &packages, &[], &generation()).unwrap();
        assert_eq!(count, 3);
        let index = load_index(Mode::Available);
        assert_eq!(index.len(), 3);
        let loaded = load_packages(Mode::Available);
        assert_eq!(loaded.len(), 3);
        let key = packages[0].key.clone();
        let found = lookup_in_mode(Mode::Available, &key).expect("lookup");
        assert_eq!(found.name, "alpha");
        assert_eq!(found.repo, "core");
    }

    #[test]
    fn cache_write_and_read_span_many_shards() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("FZPM_CACHE_DIR", dir.path());
        }
        let packages: Vec<Package> = (0..300)
            .map(|index| pkg(&format!("pkg-{index:03}"), "extra"))
            .collect();
        write_cache_at(Mode::Available, &packages, &[], &generation()).unwrap();

        let loaded = load_packages(Mode::Available);
        assert_eq!(loaded.len(), packages.len());
        let names: Vec<&str> = loaded.iter().map(|pkg| pkg.name.as_str()).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted, "shards are merged in deterministic order");
    }

    #[test]
    fn duplicate_keys_are_written_once() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("FZPM_CACHE_DIR", dir.path());
        }
        let first = pkg("duplicate", "extra");
        let second = first.clone();
        write_cache_at(Mode::Available, &[first, second], &[], &generation()).unwrap();
        assert_eq!(load_packages(Mode::Available).len(), 1);
        assert!(is_coherent(Mode::Available));
    }

    #[test]
    fn missing_shard_hash_is_incoherent() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("FZPM_CACHE_DIR", dir.path());
        }
        write_cache_at(Mode::Available, &[pkg("foo", "extra")], &[], &generation()).unwrap();
        let mut meta = load_meta(Mode::Available).expect("meta");
        assert!(!meta.shards.is_empty());
        meta.shards[0].hash = 0;
        fs::write(
            meta_path(Mode::Available),
            serde_json::to_vec(&meta).unwrap(),
        )
        .unwrap();
        assert!(!is_coherent(Mode::Available));
        assert!(load_coherent(Mode::Available).is_none());
    }

    #[test]
    fn action_in_progress_forces_a_stale_snapshot() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("FZPM_CACHE_DIR", dir.path());
        }
        let action = ActionGuard::begin().unwrap();
        write_cache_at(Mode::Available, &[pkg("foo", "extra")], &[], "active").unwrap();
        let meta = load_meta(Mode::Available).expect("meta");
        assert!(
            meta.generation.ends_with(":in-progress"),
            "{}",
            meta.generation
        );
        assert!(generation_is_stale(Mode::Available));
        drop(action);
        assert!(generation_is_stale(Mode::Available));
    }

    #[test]
    fn malformed_action_marker_is_removed() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("FZPM_CACHE_DIR", dir.path());
        }
        fs::create_dir_all(root()).unwrap();
        fs::write(root().join(".action-999999"), b"garbage\n").unwrap();
        write_cache_at(Mode::Available, &[pkg("foo", "extra")], &[], "active").unwrap();
        let meta = load_meta(Mode::Available).expect("meta");
        assert!(
            !meta.generation.ends_with(":in-progress"),
            "{}",
            meta.generation
        );
        assert!(!root().join(".action-999999").exists());
    }

    #[test]
    fn pending_clear_names_cannot_escape_the_cache_root() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        fs::create_dir_all(cache.join("v11")).unwrap();
        fs::write(cache.join("v11/.fzpm-cache"), b"fzpm\n").unwrap();
        let victim = dir.path().join("victim");
        fs::create_dir_all(&victim).unwrap();
        fs::write(victim.join("keep"), b"keep").unwrap();
        fs::write(cache.join(".clear-pending"), b"../victim\n").unwrap();
        unsafe {
            std::env::set_var("FZPM_CACHE_DIR", &cache);
        }
        clear().unwrap();
        assert!(
            victim.join("keep").exists(),
            "pending clear escaped the cache root"
        );
    }

    #[test]
    fn exclusive_root_lock_reports_busy_while_shared_is_held() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("FZPM_CACHE_DIR", dir.path());
        }
        let shared = RootLock::acquire(false);
        assert!(matches!(RootLock::try_exclusive(), Err(LockError::Busy)));
        drop(shared);
        assert!(RootLock::try_exclusive().is_ok());
    }

    #[test]
    fn marker_without_start_time_is_treated_as_alive() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("FZPM_CACHE_DIR", dir.path());
        }
        fs::create_dir_all(root()).unwrap();
        let pid = std::process::id();
        fs::write(root().join(format!(".action-{pid}")), format!("{pid}\n")).unwrap();
        write_cache_at(Mode::Available, &[pkg("foo", "extra")], &[], "active").unwrap();
        let meta = load_meta(Mode::Available).expect("meta");
        assert!(
            meta.generation.ends_with(":in-progress"),
            "{}",
            meta.generation
        );
        let _ = fs::remove_file(root().join(format!(".action-{pid}")));
    }

    #[test]
    fn snapshot_lines_sort_and_prepend_all_marker() {
        let packages = vec![pkg("beta", "extra"), pkg("alpha", "core")];
        let lines = snapshot_lines(&packages, true);
        assert_eq!(lines[0], Package::all_marker().index_line());
        assert!(lines[1].starts_with("alpha\t"));
        assert!(lines[2].starts_with("beta\t"));
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn snapshot_lines_omit_all_marker_without_updates() {
        let lines = snapshot_lines(&[], true);
        assert!(lines.is_empty(), "no updates means no ALL row: {lines:?}");
    }

    #[test]
    fn prune_removes_old_snapshots_and_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let old = SystemTime::now() - Duration::from_secs(7200);
        let make_old = |name: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, b"x").unwrap();
            let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.set_times(std::fs::FileTimes::new().set_modified(old))
                .unwrap();
            path
        };
        let old_snapshot = make_old("snapshot-1.tsv");
        let old_temp = make_old("snapshot-2.tmp.3");
        let recent = dir.path().join("snapshot-3.tsv");
        std::fs::write(&recent, b"x").unwrap();
        let unrelated = dir.path().join("other.tsv");
        std::fs::write(&unrelated, b"x").unwrap();

        prune_snapshots_in(dir.path());

        assert!(!old_snapshot.exists());
        assert!(!old_temp.exists());
        assert!(recent.exists());
        assert!(unrelated.exists());
    }

    #[test]
    fn prune_keeps_an_old_session_while_its_process_is_alive() {
        let dir = tempfile::tempdir().unwrap();
        let old = SystemTime::now() - Duration::from_secs(7200);
        let path = dir
            .path()
            .join(format!("session-{}.tsv", std::process::id()));
        std::fs::write(&path, b"x").unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();

        prune_snapshots_in(dir.path());

        assert!(
            path.exists(),
            "an open picker's session index must survive pruning"
        );
    }

    #[test]
    fn missing_paths_session_lookup_and_clear() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("FZPM_CACHE_DIR", dir.path());
            std::env::remove_var("FZPM_SESSION_INDEX");
        }

        // Absent cache directories are normal, not errors.
        assert!(load_index(Mode::Available).is_empty());
        assert!(load_packages(Mode::Available).is_empty());
        assert!(lookup("missing:::key").is_none());
        assert!(!generation_is_stale(Mode::Available));
        assert!(load_meta(Mode::Available).is_none());
        assert_eq!(cache_age_seconds(Mode::Available), None);

        // An index without metadata is older than every generation.
        let index_dir = mode_dir(Mode::Available);
        std::fs::create_dir_all(&index_dir).unwrap();
        std::fs::write(index_path(Mode::Available), b"foo\tpacman:::foo\n").unwrap();
        assert!(generation_is_stale(Mode::Available));
        let _ = std::fs::remove_file(meta_path(Mode::Available));

        // Session index is preferred over the persisted shards.
        let first = pkg("session-only", "extra");
        let session = dir.path().join("session-index.tsv");
        std::fs::write(&session, first.record_line() + "\n").unwrap();
        unsafe {
            std::env::set_var("FZPM_SESSION_INDEX", &session);
        }
        assert_eq!(
            lookup_in_mode(Mode::Available, &first.key).map(|p| p.name),
            Some("session-only".to_string())
        );
        assert_eq!(
            lookup(&first.key).map(|p| p.name),
            Some("session-only".to_string())
        );
        unsafe {
            std::env::remove_var("FZPM_SESSION_INDEX");
        }

        // The per-process session file is also searched.
        let second = pkg("process-session", "extra");
        let (path, mut file) = create_session_file().unwrap();
        append_session(&mut file, &second).unwrap();
        assert_eq!(
            lookup(&second.key).map(|p| p.name),
            Some("process-session".to_string())
        );
        remove_session_file(&path);
        assert!(!path.exists());

        // Writing an empty snapshot removes stale shards from a larger one.
        write_cache_at(
            Mode::Available,
            &[first.clone(), second],
            &[],
            &generation(),
        )
        .unwrap();
        let shards_after = std::fs::read_dir(records_dir(Mode::Available))
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .map(|e| e.file_name().to_string_lossy().ends_with(".tsv"))
                    .unwrap_or(false)
            })
            .count();
        assert!(shards_after > 0);
        write_cache_at(Mode::Available, &[], &[], &generation()).unwrap();
        let shards_empty = std::fs::read_dir(records_dir(Mode::Available))
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .map(|e| e.file_name().to_string_lossy().ends_with(".tsv"))
                    .unwrap_or(false)
            })
            .count();
        assert_eq!(shards_empty, 0);

        clear().unwrap();
        assert!(!root().exists());
    }
}
