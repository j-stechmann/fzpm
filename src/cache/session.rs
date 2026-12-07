// SPDX-License-Identifier: GPL-2.0-only

//! Session, snapshot and pruning files owned by the picker and preview.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::error::Result;
use crate::model::Package;

use super::{RootLock, mark_cache_root, process_is_alive, root};

pub fn session_path() -> PathBuf {
    root().join(format!("session-{}.tsv", std::process::id()))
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

pub(super) fn prune_snapshots_in(dir: &Path) {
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

pub(super) fn find_in_file(path: &Path, key: &str) -> Option<Package> {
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
    let _root_lock = RootLock::acquire_shared_or_warn("creating the picker session");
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
