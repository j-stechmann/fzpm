// SPDX-License-Identifier: GPL-2.0-only

use std::fs;

use serde::{Deserialize, Serialize};

use crate::model::BackendStat;
use crate::util::now_secs;

use super::{CACHE_VERSION, Mode, meta_path};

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
