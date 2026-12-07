// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::error::{AppError, Result};
use crate::model::{BackendStat, Package};
use crate::util::now_secs;

use super::read::load_packages_with_manifest;
use super::validate::{fnv1a_bytes, line_hash};
use super::{
    CACHE_VERSION, CacheMeta, Mode, ModeLock, RootLock, ShardInfo, action_in_progress, index_path,
    load_meta, mark_cache_root, meta_path, mode_dir, records_dir, shard_for,
};

fn shard_lines_hash(lines: &[String]) -> u64 {
    let mut bytes = Vec::new();
    for line in lines {
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
    }
    fnv1a_bytes(&bytes)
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
    let _root_lock = RootLock::acquire_shared_or_warn("writing the refreshed cache");
    mark_cache_root()?;
    let _lock = ModeLock::acquire(mode, true);
    let packages = merge_refresh_locked(mode, fresh, failed, keep_failed, keep_unrefreshed);
    let total = write_cache_at_locked(mode, &packages, stats, generation)?;
    Ok(RefreshedCache { packages, total })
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
    let _root_lock = RootLock::acquire_shared_or_warn("writing the cache");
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
    let _root_lock = RootLock::acquire_shared_or_warn("writing the picker snapshot");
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

pub(crate) fn write_atomic_bytes(tmp: &Path, final_path: &Path, bytes: &[u8]) -> Result<()> {
    let (mut file, tmp_path) = create_temp_file(tmp)?;
    file.write_all(bytes)?;
    file.flush()?;
    drop(file);
    fs::rename(tmp_path, final_path)?;
    Ok(())
}
