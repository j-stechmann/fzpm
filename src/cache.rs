// SPDX-License-Identifier: GPL-2.0-only

mod action;
mod clear;
mod lock;
mod meta;
mod paths;
mod read;
mod session;
mod validate;
mod write;

pub use action::{
    ActionGuard, bump_generation, generation, generation_is_stale, generation_path,
    reap_dead_action_markers,
};
pub(crate) use action::{action_in_progress, mark_cache_root, process_is_alive};
pub use clear::{ClearOutcome, clear, clear_check};
pub(crate) use lock::{LockError, ModeLock, RootLock};
pub use meta::{CacheMeta, ShardInfo, cache_age_seconds, load_meta, meta_age_seconds};
pub(crate) use paths::{CACHE_MARKER, shard_for};
pub use paths::{
    CACHE_VERSION, has_cache_data, has_index, index_path, meta_path, mode_dir, pacman_sync_dir,
    records_dir, root,
};
pub(crate) use read::cached_updates;
pub use read::{
    IndexEntry, Snapshot, Validation, is_coherent, load_coherent, load_current_index, load_index,
    load_index_coherent, load_packages, load_update_snapshot, lookup, lookup_in_mode,
    parse_index_line,
};
pub use session::{
    append_session, create_session_file, prune_snapshots, remove_session_file, session_path,
    snapshot_path,
};
pub(crate) use write::write_atomic_bytes;
pub(crate) use write::write_refreshed;
pub use write::{snapshot_lines, write_cache_at, write_snapshot};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BackendId, Package, Status};
    use std::fs;
    use std::sync::Mutex;
    use std::time::{Duration, SystemTime};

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
        let index = load_index(Mode::Available).unwrap();
        assert_eq!(index.len(), 3);
        let loaded = load_packages(Mode::Available).unwrap();
        assert_eq!(loaded.len(), 3);
        let key = packages[0].key.clone();
        let found = lookup_in_mode(Mode::Available, &key)
            .unwrap()
            .expect("lookup");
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

        let loaded = load_packages(Mode::Available).unwrap();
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
        assert_eq!(load_packages(Mode::Available).unwrap().len(), 1);
        assert!(is_coherent(Mode::Available).unwrap());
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
        assert!(!is_coherent(Mode::Available).unwrap());
        assert!(load_coherent(Mode::Available).unwrap().is_none());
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
        let shared = RootLock::acquire(false).expect("shared root lock");
        assert!(matches!(RootLock::try_exclusive(), Err(LockError::Busy)));
        drop(shared);
        assert!(RootLock::try_exclusive().is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn shared_mode_lock_opens_an_existing_read_only_lock_file() {
        use std::os::unix::fs::PermissionsExt;

        let _guard = ENV_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("FZPM_CACHE_DIR", dir.path());
        }
        let dir = mode_dir(Mode::Available);
        fs::create_dir_all(&dir).unwrap();
        let lock = dir.join(".lock");
        fs::write(&lock, b"").unwrap();
        fs::set_permissions(&lock, fs::Permissions::from_mode(0o444)).unwrap();

        // Readers must not need to create or write the lock file.
        let guard = ModeLock::acquire(Mode::Available, false).expect("shared mode lock");
        drop(guard);
    }

    #[test]
    fn real_lock_errors_are_not_degraded_to_unlocked() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache-is-a-file");
        fs::write(&cache, b"not a directory").unwrap();
        unsafe {
            std::env::set_var("FZPM_CACHE_DIR", &cache);
        }
        // Only an unsupported filesystem may degrade; a directory that cannot
        // be used as a lock must fail instead of silently continuing unlocked.
        assert!(matches!(
            RootLock::acquire_shared_checked(),
            Err(LockError::Other(_))
        ));
        assert!(matches!(
            RootLock::try_exclusive(),
            Err(LockError::Other(_))
        ));
        // The per-mode write lock must not silently degrade either.
        assert!(matches!(
            ModeLock::acquire(Mode::Available, true),
            Err(LockError::Other(_))
        ));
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

        session::prune_snapshots_in(dir.path());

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

        session::prune_snapshots_in(dir.path());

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
        assert!(load_index(Mode::Available).unwrap().is_empty());
        assert!(load_packages(Mode::Available).unwrap().is_empty());
        assert!(lookup("missing:::key").unwrap().is_none());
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
            lookup_in_mode(Mode::Available, &first.key)
                .unwrap()
                .map(|p| p.name),
            Some("session-only".to_string())
        );
        assert_eq!(
            lookup(&first.key).unwrap().map(|p| p.name),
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
            lookup(&second.key).unwrap().map(|p| p.name),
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
