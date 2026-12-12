// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{BTreeMap, HashSet};
use std::fs;

use crate::model::Package;
use crate::util::fnv1a;

use super::{CacheMeta, IndexEntry, Mode, ShardInfo, has_cache_data, records_dir};

pub(super) fn meta_is_coherent(mode: Mode, meta: &CacheMeta, index: &[IndexEntry]) -> bool {
    if meta.count != index.len() || unique_key_count(index) != index.len() {
        return false;
    }
    let backend_total: usize = meta.backends.iter().map(|stat| stat.count).sum();
    if backend_total != meta.count {
        return false;
    }
    index_hash(index) == meta.index_hash && shard_manifest_matches(mode, &meta.shards)
}

pub(super) fn index_hash(index: &[IndexEntry]) -> u64 {
    line_hash(index.iter().map(|entry| entry.line.clone()))
}

fn records_hash(packages: &[Package]) -> u64 {
    line_hash(packages.iter().map(Package::record_line))
}

pub(super) fn line_hash(lines: impl Iterator<Item = String>) -> u64 {
    let mut lines: Vec<String> = lines.collect();
    lines.sort_unstable();
    fnv1a(&lines.join("\n"))
}

pub(super) fn fnv1a_bytes(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn unique_key_count(index: &[IndexEntry]) -> usize {
    index
        .iter()
        .map(|entry| entry.key.as_str())
        .collect::<HashSet<_>>()
        .len()
}

pub(super) fn parts_are_coherent(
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

/// The two flags every snapshot read reports.
pub(super) fn snapshot_flags(mode: Mode, meta: Option<&CacheMeta>, current: &str) -> (bool, bool) {
    let has_data = has_cache_data(mode);
    let generation_stale = if !has_data {
        false
    } else {
        meta.map(|meta| meta.generation != current).unwrap_or(true)
    };
    (has_data, generation_stale)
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
