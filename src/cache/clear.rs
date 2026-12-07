// SPDX-License-Identifier: GPL-2.0-only

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{AppError, Result};
use crate::model::Package;

use super::{CACHE_MARKER, LockError, Mode, RootLock, parse_index_line, write_atomic_bytes};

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
        if !crate::key::is_well_formed(&entry.key) {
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
