// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::model::{BackendStat, Package};
use crate::util::{cache_root, ensure_parent, fnv1a, now_secs};

pub const CACHE_VERSION: u32 = 9;
const SHARDS: u64 = 128;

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

    pub fn all() -> [Mode; 3] {
        [Mode::Available, Mode::Installed, Mode::Updates]
    }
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
}

#[derive(Clone, Debug)]
pub struct IndexEntry {
    /// The complete fzf input line: `name<TAB>rest<TAB>key`.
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

pub fn generation_path() -> PathBuf {
    root().join("generation")
}

/// Token identifying the last successful mutating action. Every cache write
/// records the token it was built under; a different current token means the
/// package managers may have changed the system since then.
pub fn generation() -> String {
    fs::read_to_string(generation_path())
        .map(|value| value.trim().to_string())
        .unwrap_or_default()
}

/// Record that the system changed. Caches written before this call become
/// stale without being deleted, so pickers can still open instantly and then
/// replace their list with the fresh snapshot.
pub fn bump_generation() -> Result<String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let token = format!(
        "{nanos}-{}-{}",
        std::process::id(),
        GENERATION_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let final_path = generation_path();
    let tmp_path = final_path.with_extension(format!("tmp.{}", std::process::id()));
    ensure_parent(&final_path)?;
    write_atomic_bytes(&tmp_path, &final_path, token.as_bytes())?;
    Ok(token)
}

/// Whether the raw snapshot token predates the current generation.
///
/// Runtime freshness is view-aware: [`crate::backend::Manager::is_stale`] also
/// requires every enabled and detected backend to have statistics in the
/// snapshot, which lets rows from disabled backends be preserved without
/// keeping the visible cache stale forever. An absent cache is not "stale";
/// callers check [`has_index`] for that.
#[cfg(test)]
fn is_stale(mode: Mode) -> bool {
    if !has_index(mode) {
        return false;
    }
    match load_meta(mode) {
        Some(meta) => meta.generation != generation(),
        None => true,
    }
}

/// Packages from the update cache used to plan a full upgrade.
///
/// Stale rows predate a successful action and may name packages that are
/// already gone. Callers that display them must first check the manager-aware
/// freshness rule; the planner itself only uses rows from the backends it
/// handles.
pub(crate) fn cached_updates() -> Vec<Package> {
    let mut packages = load_packages(Mode::Updates);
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
pub(crate) fn merge_refresh(
    mode: Mode,
    fresh: Vec<Package>,
    failed: &HashSet<String>,
    keep_failed: bool,
    keep_unrefreshed: impl Fn(&Package) -> bool,
) -> Vec<Package> {
    let old = load_packages(mode);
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
        if !is_snapshot {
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

pub fn load_index(mode: Mode) -> Vec<IndexEntry> {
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
    let (_, key) = line.rsplit_once('\t')?;
    if key.is_empty() {
        return None;
    }
    Some(IndexEntry {
        line: line.to_string(),
        key: key.to_string(),
    })
}

pub fn load_meta(mode: Mode) -> Option<CacheMeta> {
    let data = fs::read(meta_path(mode)).ok()?;
    serde_json::from_slice(&data).ok()
}

pub fn cache_age_seconds(mode: Mode) -> Option<i64> {
    let meta = load_meta(mode)?;
    Some((now_secs() - meta.updated_at).max(0))
}

fn shard_for(key: &str) -> u64 {
    fnv1a(key) % SHARDS
}

/// Write a complete snapshot of `packages` as the cache for `mode`.
///
/// All files are written atomically (temp file + rename), so a concurrently
/// running instance never observes a half-written cache.
///
/// `generation` is the token observed when the refresh started. If a
/// successful action bumps the generation while the refresh is in flight, the
/// resulting snapshot is correctly treated as stale.
pub fn write_cache_at(
    mode: Mode,
    packages: &[Package],
    stats: &[BackendStat],
    generation: &str,
) -> Result<usize> {
    let packages = sorted_packages(packages);
    let previous = load_meta(mode)
        .map(|meta| meta.backends)
        .unwrap_or_default();
    let mut stats = stats.to_vec();
    normalize_stats(&packages, &mut stats, &previous);
    write_records(mode, &packages)?;
    write_index(mode, &packages)?;
    write_meta(mode, packages.len(), &stats, generation)?;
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
        error: None,
        note,
        preserved: true,
        metadata_stale,
    }
}

/// Persist package records sharded by key. The cache stores exactly what the
/// backends (and therefore the package managers) reported; no deduplication
/// happens here.
fn write_records(mode: Mode, packages: &[&Package]) -> Result<()> {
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
    for (index, result) in results.into_iter().enumerate() {
        result?;
        written.push(format!("{:03}.tsv", shards[index].0));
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
    Ok(())
}

/// Write the visible fzf index (`name<TAB>key`) in display order.
fn write_index(mode: Mode, packages: &[&Package]) -> Result<()> {
    let dir = mode_dir(mode);
    let index_lines: Vec<String> = packages.iter().map(|pkg| pkg.index_line()).collect();
    let index_tmp = dir.join(format!(".index.tsv.{}.tmp", std::process::id()));
    write_lines_atomic(&index_tmp, &index_path(mode), &index_lines)
}

fn write_meta(mode: Mode, count: usize, stats: &[BackendStat], generation: &str) -> Result<()> {
    let meta = CacheMeta {
        version: CACHE_VERSION,
        mode: mode.name().to_string(),
        updated_at: now_secs(),
        count,
        generation: generation.to_string(),
        backends: stats.to_vec(),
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
    let tmp_path = path.with_extension(format!("tmp.{}", std::process::id()));
    write_lines_atomic(&tmp_path, path, lines)
}

fn write_lines_atomic(tmp: &Path, final_path: &Path, lines: &[String]) -> Result<()> {
    let file = File::create(tmp)?;
    let mut writer = BufWriter::new(file);
    for line in lines {
        writer.write_all(line.as_bytes())?;
        writer.write_all(b"\n")?;
    }
    writer.flush()?;
    drop(writer);
    fs::rename(tmp, final_path)?;
    Ok(())
}

fn write_atomic_bytes(tmp: &Path, final_path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = File::create(tmp)?;
    file.write_all(bytes)?;
    file.flush()?;
    drop(file);
    fs::rename(tmp, final_path)?;
    Ok(())
}

/// Load every record for a mode. Used by non-interactive list/search and by
/// the "ALL" update flow; the updates cache is small, the available cache is
/// larger but still only a few tens of megabytes.
pub fn load_packages(mode: Mode) -> Vec<Package> {
    let dir = records_dir(mode);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("tsv"))
        .collect();
    paths.sort();

    // Shards are independent; read them concurrently and concatenate in shard
    // order so the result does not depend on which read finishes first.
    let chunks = crate::util::parallel_map(&paths, |path| {
        let mut packages = Vec::new();
        let Ok(file) = File::open(path) else {
            return packages;
        };
        for line in BufReader::new(file)
            .lines()
            .map_while(std::result::Result::ok)
        {
            if let Some(pkg) = Package::from_record(&line) {
                packages.push(pkg);
            }
        }
        packages
    });
    let mut packages: Vec<Package> = chunks.into_iter().flatten().collect();
    packages.sort_by_key(|a| a.name.to_lowercase());
    packages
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
        let path = records_dir(mode).join(format!("{:03}.tsv", shard_for(key)));
        if let Some(pkg) = find_in_file(&path, key) {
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
    let path = records_dir(mode).join(format!("{:03}.tsv", shard_for(key)));
    find_in_file(&path, key)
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
    let path = session_path();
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

pub fn clear() -> Result<()> {
    // Remove every version directory, including snapshots left by an older
    // cache format, but never unrelated files in an overridden cache root.
    let entries = match fs::read_dir(crate::util::cache_root()) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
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
        if path.is_dir() {
            fs::remove_dir_all(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }
    Ok(())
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
        assert!(!is_stale(Mode::Available));
        assert!(load_meta(Mode::Available).is_none());
        assert_eq!(cache_age_seconds(Mode::Available), None);

        // An index without metadata is older than every generation.
        let index_dir = mode_dir(Mode::Available);
        std::fs::create_dir_all(&index_dir).unwrap();
        std::fs::write(index_path(Mode::Available), b"foo\tpacman:::foo\n").unwrap();
        assert!(is_stale(Mode::Available));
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
