// SPDX-License-Identifier: GPL-2.0-only

use std::fs;
use std::path::PathBuf;

use super::Mode;
use crate::util::{cache_root, fnv1a};

pub const CACHE_VERSION: u32 = 11;

const SHARDS: u64 = 128;

pub(crate) const CACHE_MARKER: &str = ".fzpm-cache";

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

pub(crate) fn shard_for(key: &str) -> u64 {
    fnv1a(key) % SHARDS
}
