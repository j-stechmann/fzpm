// SPDX-License-Identifier: GPL-2.0-only

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::model::Package;

use super::validate::{
    fnv1a_bytes, index_hash, meta_is_coherent, parts_are_coherent, snapshot_flags,
};
use super::{
    CacheMeta, Mode, ModeLock, ShardInfo, generation, index_path, load_meta, records_dir, session,
    shard_for,
};

#[derive(Clone, Debug)]
pub struct IndexEntry {
    /// The package name before the tab.
    pub name: String,
    /// The complete fzf input line: `name<TAB>key`.
    pub line: String,
    pub key: String,
}

/// Whether the index, metadata and record shards are one coherent snapshot.
///
/// A crash or a concurrent writer can otherwise leave an index from one
/// snapshot with records from another. Such a cache must be rebuilt instead of
/// being trusted as a complete (or genuinely empty) answer.
pub fn is_coherent(mode: Mode) -> Result<bool> {
    Ok(Snapshot::read(mode, Validation::Index)?.coherent)
}

/// How deeply a snapshot read validates the cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Validation {
    /// Validate the index digest, counts and shard manifest without parsing
    /// every record.
    Index,
    /// Also parse records and validate record hashes and key equality.
    Records,
}

/// One locked read of a mode's cache.
pub struct Snapshot {
    pub has_data: bool,
    pub coherent: bool,
    pub generation_stale: bool,
    pub meta: Option<CacheMeta>,
    pub index: Vec<IndexEntry>,
    /// Records for [`Validation::Records`]; empty for [`Validation::Index`].
    pub packages: Vec<Package>,
    /// Generation token observed while reading.
    pub generation: String,
}

impl Snapshot {
    /// Read the snapshot under one shared lock, reporting partial data and a
    /// coherence verdict even when the cache is missing or corrupt.
    pub fn read(mode: Mode, validation: Validation) -> Result<Self> {
        let _lock = ModeLock::acquire(mode, false)?;
        let meta = load_meta(mode);
        let index = load_index_unlocked(mode);
        let (packages, coherent) = match (&meta, validation) {
            (Some(meta), Validation::Index) => (Vec::new(), meta_is_coherent(mode, meta, &index)),
            (Some(meta), Validation::Records) => {
                let (packages, shards_valid) =
                    load_packages_with_manifest(mode, Some(&meta.shards));
                let coherent = shards_valid && parts_are_coherent(mode, meta, &index, &packages);
                (packages, coherent)
            }
            (None, _) => (Vec::new(), false),
        };
        // Read the generation after the snapshot so a bump that races with this
        // read is observed. `bump_generation` takes only the root lock, not the
        // per-mode lock, so it can change while this read holds the mode lock.
        let current = generation();
        let (has_data, generation_stale) = snapshot_flags(mode, meta.as_ref(), &current);
        Ok(Self {
            has_data,
            coherent,
            generation_stale,
            meta,
            index,
            packages,
            generation: current,
        })
    }

    /// Read the snapshot and require it to be coherent with metadata present.
    pub fn load(mode: Mode, validation: Validation) -> Result<Option<Self>> {
        let snapshot = Self::read(mode, validation)?;
        Ok((snapshot.coherent && snapshot.meta.is_some()).then_some(snapshot))
    }
}

/// Index-only validated read used by picker startup. It checks the index
/// digest, counts and shard manifest without parsing every record; per-shard
/// lookup validation protects previews and name resolution.
pub fn load_index_coherent(mode: Mode) -> Result<Option<Vec<IndexEntry>>> {
    Ok(Snapshot::load(mode, Validation::Index)?.map(|snapshot| snapshot.index))
}

/// Read and validate the index and records together. Returns `None` for a
/// missing, partial, corrupt or concurrently changing snapshot.
pub fn load_coherent(mode: Mode) -> Result<Option<Snapshot>> {
    Snapshot::load(mode, Validation::Records)
}

/// Packages from the update cache used to plan a full upgrade.
///
/// Stale rows predate an action that started a command and may name packages that are
/// already gone. Callers that display them must first check the manager-aware
/// freshness rule; the planner itself only uses rows from the backends it
/// handles.
pub(crate) fn cached_updates() -> Result<Vec<Package>> {
    Ok(load_update_snapshot()?
        .map(|snapshot| snapshot.packages)
        .unwrap_or_default())
}

/// Load an index only when the snapshot was built under the current
/// generation. Cross-mode ownership decisions use this so a stale installed
/// row cannot authorize an install/update after an action.
pub fn load_current_index(mode: Mode) -> Result<Option<Vec<IndexEntry>>> {
    let _lock = ModeLock::acquire(mode, false)?;
    let Some(meta) = load_meta(mode) else {
        return Ok(None);
    };
    let index = load_index_unlocked(mode);
    if meta.count != index.len() || index_hash(&index) != meta.index_hash {
        return Ok(None);
    }
    Ok((meta.generation == generation()).then_some(index))
}

pub fn load_index(mode: Mode) -> Result<Vec<IndexEntry>> {
    let _lock = ModeLock::acquire(mode, false)?;
    let index = load_index_unlocked(mode);
    Ok(match load_meta(mode) {
        Some(meta) if meta.count == index.len() && index_hash(&index) == meta.index_hash => index,
        // A missing or mismatched index is not evidence of ownership.
        _ => Vec::new(),
    })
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

/// Load every record for a mode. Used by non-interactive list/search and by
/// the "ALL" update flow; the updates cache is small, the available cache is
/// larger but still only a few tens of megabytes.
pub fn load_packages(mode: Mode) -> Result<Vec<Package>> {
    let _lock = ModeLock::acquire(mode, false)?;
    Ok(load_packages_unlocked(mode))
}

fn load_packages_unlocked(mode: Mode) -> Vec<Package> {
    load_packages_with_manifest(mode, None).0
}

pub(super) fn load_packages_with_manifest(
    mode: Mode,
    manifest: Option<&[ShardInfo]>,
) -> (Vec<Package>, bool) {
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

/// Read the update metadata, generation token and records under one shared
/// lock so the table and its warnings describe the same snapshot.
pub fn load_update_snapshot() -> Result<Option<Snapshot>> {
    let Some(mut snapshot) = Snapshot::load(Mode::Updates, Validation::Records)? else {
        return Ok(None);
    };
    snapshot.packages.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Some(snapshot))
}

/// Look up a single record, preferring the live session index (entries that
/// arrived after fzf was launched) and then the persisted shard store.
pub fn lookup(key: &str) -> Result<Option<Package>> {
    if let Ok(path) = std::env::var("FZPM_SESSION_INDEX")
        && let Some(pkg) = session::find_in_file(Path::new(&path), key)
    {
        return Ok(Some(pkg));
    }
    let session = session::session_path();
    if let Some(pkg) = session::find_in_file(&session, key) {
        return Ok(Some(pkg));
    }
    for mode in Mode::all() {
        if let Some(pkg) = find_in_verified_shard(mode, key)? {
            return Ok(Some(pkg));
        }
    }
    Ok(None)
}

pub fn lookup_in_mode(mode: Mode, key: &str) -> Result<Option<Package>> {
    if let Ok(path) = std::env::var("FZPM_SESSION_INDEX")
        && let Some(pkg) = session::find_in_file(Path::new(&path), key)
    {
        return Ok(Some(pkg));
    }
    find_in_verified_shard(mode, key)
}

/// Look up a key in one shard only after checking that the shard still matches
/// the hash recorded in the snapshot metadata. A same-size edited record is
/// therefore never trusted for previews or explicit-name resolution.
fn find_in_verified_shard(mode: Mode, key: &str) -> Result<Option<Package>> {
    let _lock = ModeLock::acquire(mode, false)?;
    let name = format!("{:03}.tsv", shard_for(key));
    let Some(meta) = load_meta(mode) else {
        return Ok(None);
    };
    let Some(shard) = meta.shards.iter().find(|shard| shard.name == name) else {
        return Ok(None);
    };
    let Ok(bytes) = fs::read(records_dir(mode).join(&name)) else {
        return Ok(None);
    };
    if fnv1a_bytes(&bytes) != shard.hash {
        return Ok(None);
    }
    Ok(find_in_text(&String::from_utf8_lossy(&bytes), key))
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
