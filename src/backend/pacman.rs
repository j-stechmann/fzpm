// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use flate2::read::GzDecoder;
use tar::Archive;

use super::{
    Action, Backend, BackendError, CommandSpec, PacmanConfig, Plan, Preview, RefreshRequest,
};
use crate::cache::Mode;
use crate::cancel::{self, CancelToken};
use crate::model::{BackendId, Package, Status};
use crate::util::{
    command_exists, format_timestamp, parallel_map, run_capture, run_capture_env, truncate,
};

#[derive(Clone, Debug)]
struct ScratchState {
    dbpath: Option<PathBuf>,
    note: String,
    /// A rootless refresh was attempted but failed, so the listing uses the
    /// system's existing sync databases.
    metadata_failed: bool,
}

/// All active sync databases. This is only used to look up metadata for the
/// names the package manager reports; no repository precedence is applied.
fn sync_dbs_in(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dbs: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(".db") {
                return None;
            }
            let repo = name.trim_end_matches(".db").to_string();
            if repo.is_empty() {
                None
            } else {
                Some((repo, entry.path()))
            }
        })
        .collect();
    dbs.sort_by(|a, b| a.0.cmp(&b.0));
    dbs
}

fn sync_dir_has_dbs(dir: &Path) -> bool {
    !sync_dbs_in(&dir.join("sync")).is_empty()
}

/// Held while `checkupdates` runs. Concurrent fzpm instances share the same
/// scratch database; without this they all try to sync it, fail on pacman's
/// lock, and retry, multiplying mirror traffic.
struct ScratchLock {
    #[cfg(unix)]
    _file: File,
}

#[cfg(unix)]
fn lock_scratch(dir: &Path, cancel: &CancelToken) -> Result<ScratchLock, String> {
    use std::os::fd::AsRawFd;

    let path = dir.join("checkupdates.lock");
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let started = Instant::now();
    loop {
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(ScratchLock { _file: file });
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EWOULDBLOCK) {
            return Err(format!("cannot lock {}: {err}", path.display()));
        }
        if cancel.is_cancelled() {
            return Err("refresh cancelled".to_string());
        }
        // Do not hang forever behind a stuck instance. A legitimate
        // checkupdates should finish well inside this window.
        if started.elapsed() > Duration::from_secs(60) {
            return Err("timed out waiting for another fzpm checkupdates".to_string());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
fn try_lock_scratch(dir: &Path) -> Option<ScratchLock> {
    use std::os::fd::AsRawFd;

    let path = dir.join("checkupdates.lock");
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .ok()?;
    (unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0)
        .then_some(ScratchLock { _file: file })
}

#[cfg(not(unix))]
fn lock_scratch(_dir: &Path, _cancel: &CancelToken) -> Result<ScratchLock, String> {
    Ok(ScratchLock {})
}

#[cfg(not(unix))]
fn try_lock_scratch(_dir: &Path) -> Option<ScratchLock> {
    None
}

/// A held shared lock on the scratch database. Readers keep this alive while
/// the pacman child runs, so a concurrent re-sync cannot replace the DBs under
/// them.
pub struct ScratchDb {
    dir: PathBuf,
    #[cfg(unix)]
    _lock: Arc<File>,
    _root_lock: crate::cache::RootLock,
}

impl ScratchDb {
    pub fn path(&self) -> &Path {
        &self.dir
    }
}

#[cfg(not(unix))]
fn fresh_sync_db_path() -> Option<PathBuf> {
    let dir = crate::cache::pacman_sync_dir();
    (dir.join("fresh").is_file() && sync_dir_has_dbs(&dir)).then_some(dir)
}

/// The scratch database populated by the last successful `checkupdates` run,
/// if it is safe to use. Previews and detail lookups hold the returned guard so
/// the re-sync marker cannot be withdrawn underneath an in-flight reader.
pub fn fresh_sync_db(checkupdates_cmd: &str) -> Option<ScratchDb> {
    let dir = crate::cache::pacman_sync_dir();
    if !command_exists(checkupdates_cmd) || !dir.join("fresh").is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;

        let root_lock = crate::cache::RootLock::acquire(false).ok()?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("checkupdates.lock"))
            .ok()?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0 {
            return None;
        }
        if dir.join("fresh").is_file() && sync_dir_has_dbs(&dir) {
            return Some(ScratchDb {
                dir,
                _lock: Arc::new(lock),
                _root_lock: root_lock,
            });
        }
        None
    }
    #[cfg(not(unix))]
    {
        fresh_sync_db_path().map(|dir| ScratchDb {
            dir,
            _root_lock: crate::cache::RootLock::acquire(false).ok()?,
        })
    }
}

pub struct Pacman {
    cfg: PacmanConfig,
    scratch: OnceLock<ScratchState>,
    scratch_fallback: Arc<AtomicBool>,
}

impl Pacman {
    pub fn new(cfg: PacmanConfig) -> Self {
        Self {
            cfg,
            scratch: OnceLock::new(),
            scratch_fallback: Arc::new(AtomicBool::new(false)),
        }
    }

    fn scratch(&self) -> &ScratchState {
        self.scratch.get_or_init(|| self.sync_scratch())
    }

    /// CachyOS's updater does the same thing: run `checkupdates` (pacman-contrib)
    /// so pacman itself refreshes a scratch database without touching the system
    /// one. Exit 0 means updates were listed, exit 2 means the fresh DB is up to
    /// date; anything else leaves us on the local sync databases.
    fn sync_scratch(&self) -> ScratchState {
        let dir = crate::cache::pacman_sync_dir();
        let marker = dir.join("fresh");
        let cancel = cancel::current().unwrap_or_default();

        if !command_exists(&self.cfg.checkupdates_cmd) {
            if dir.is_dir()
                && let Some(_lock) = try_lock_scratch(&dir)
            {
                let _ = std::fs::remove_file(&marker);
            }
            return ScratchState {
                dbpath: None,
                note:
                    "checkupdates (pacman-contrib) is not installed; using the local sync databases"
                        .to_string(),
                metadata_failed: false,
            };
        }
        // Mark before creating the scratch directory: a crash in this window
        // must not leave an unrecognizable version directory behind.
        let _ = crate::cache::mark_cache_root();
        if let Err(err) = std::fs::create_dir_all(&dir) {
            if dir.is_dir()
                && let Some(_lock) = try_lock_scratch(&dir)
            {
                let _ = std::fs::remove_file(&marker);
            }
            return ScratchState {
                dbpath: None,
                note: format!(
                    "cannot create {}: {err}; using the local sync databases",
                    dir.display()
                ),
                metadata_failed: true,
            };
        }

        // Several fzpm instances can share this scratch database. Hold a
        // cross-process lock so only one of them runs `checkupdates`; otherwise
        // they fight over pacman's lock and retry, multiplying mirror traffic.
        let _lock = match lock_scratch(&dir, &cancel) {
            Ok(lock) => lock,
            Err(err) => {
                // Even a scratch database left by an earlier successful run is
                // not evidence that this refresh reached the network, so the
                // listing must not be presented as current metadata.
                return ScratchState {
                    dbpath: None,
                    note: format!("{err}; using the local sync databases"),
                    metadata_failed: true,
                };
            }
        };

        // Withdraw the marker while the scratch database is rewritten in
        // place, so previews and -Si lookups never trust a half-updated DB.
        if let Err(err) = std::fs::remove_file(&marker)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            return ScratchState {
                dbpath: None,
                note: format!(
                    "cannot withdraw the scratch marker: {err}; using the local sync databases"
                ),
                metadata_failed: true,
            };
        }
        let mut last_detail = String::new();
        let mut last_status = None;
        for attempt in 0..3 {
            if cancel.is_cancelled() {
                break;
            }
            let output = match run_capture_env(
                &self.cfg.checkupdates_cmd,
                &["--nocolor".to_string()],
                &[("CHECKUPDATES_DB", dir.display().to_string())],
            ) {
                Ok(output) => output,
                Err(err) => {
                    let _ = std::fs::remove_file(&marker);
                    return ScratchState {
                        dbpath: None,
                        note: format!(
                            "checkupdates could not start: {err}; using the local sync databases"
                        ),
                        metadata_failed: true,
                    };
                }
            };
            let fresh = matches!(output.status.code(), Some(0) | Some(2)) && sync_dir_has_dbs(&dir);
            if fresh {
                // The marker is what previews and -Si lookups trust. It is
                // removed only if every attempt fails, so a failed refresh can
                // never leave a half-written scratch database looking fresh.
                if let Err(err) = std::fs::write(&marker, b"ok\n") {
                    return ScratchState {
                        dbpath: None,
                        note: format!(
                            "checkupdates succeeded but the scratch marker could not be written: {err}; using the local sync databases"
                        ),
                        metadata_failed: true,
                    };
                }
                return ScratchState {
                    dbpath: Some(dir),
                    note: if output.status.code() == Some(2) {
                        "no updates (fresh via checkupdates)".to_string()
                    } else {
                        "fresh via checkupdates".to_string()
                    },
                    metadata_failed: false,
                };
            }
            last_detail = truncate(String::from_utf8_lossy(&output.stderr).trim(), 160);
            last_status = Some(output.status);
            if attempt < 2 && !cancel.is_cancelled() {
                std::thread::sleep(Duration::from_millis(200 * (attempt as u64 + 1)));
            }
        }

        let _ = std::fs::remove_file(&marker);
        let note = if !last_detail.is_empty() {
            format!("checkupdates failed: {last_detail}; using the local sync databases")
        } else if let Some(status) = last_status {
            format!("checkupdates failed ({status}); using the local sync databases")
        } else {
            "checkupdates produced no sync databases; using the local sync databases".to_string()
        };
        ScratchState {
            dbpath: None,
            note,
            metadata_failed: true,
        }
    }

    fn with_dbpath(&self, args: &[&str], dbpath: Option<&Path>) -> Vec<String> {
        let mut argv: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        if let Some(dbpath) = dbpath {
            argv.push("--dbpath".into());
            argv.push(dbpath.display().to_string());
        }
        argv
    }

    /// Ensure the scratch DB exists, then hold a shared reader lock for the
    /// duration of one listing. If another process is re-syncing, fall back to
    /// the local sync databases instead of reading a half-written scratch DB.
    fn scratch_for_read(&self) -> (Option<PathBuf>, Option<ScratchDb>) {
        let scratch = self.scratch();
        if scratch.dbpath.is_none() {
            return (None, None);
        }
        let guard = fresh_sync_db(&self.cfg.checkupdates_cmd);
        if guard.is_some() {
            self.scratch_fallback.store(false, Ordering::SeqCst);
        }
        if guard.is_none() {
            // Our own sync succeeded, but another process is rewriting the
            // scratch DB (or removed its marker) before we could read it.
            // Record that this listing used the local metadata.
            self.scratch_fallback.store(true, Ordering::SeqCst);
        }
        let path = guard.as_ref().map(|db| db.path().to_path_buf());
        (path, guard)
    }

    fn sync_plan(&self) -> Plan {
        Plan::new(
            BackendId::Pacman,
            format!("{} — refresh package databases", self.cfg.pacman_cmd),
            vec![self.cfg.pacman_cmd.clone(), "-Sy".into()],
        )
        .requiring_root()
    }

    fn installed_packages(&self) -> std::result::Result<Vec<Package>, String> {
        read_installed(&self.cfg.pacman_db)
    }

    /// Metadata from the sync databases in use (the fresh scratch DB when
    /// available), keyed by package name. The first repository wins, matching
    /// the cache's one-row-per-name view.
    fn sync_entries(
        &self,
        dbpath: Option<&Path>,
    ) -> (HashMap<String, (String, DescEntry)>, Vec<String>) {
        let sync_dir = dbpath
            .map(|dbpath| dbpath.join("sync"))
            .unwrap_or_else(|| self.cfg.pacman_db.join("sync"));
        let dbs = sync_dbs_in(&sync_dir);
        let token = cancel::current();

        // Each repository's database is an independent archive. Parse them
        // concurrently and merge in repository order, so the first repository
        // still wins exactly as it did when the loop was sequential.
        let results = parallel_map(&dbs, |(repo, path)| {
            let token = token.clone();
            let outcome = cancel::with_token(token.unwrap_or_default(), || {
                if cancel::cancelled() {
                    return Ok(Vec::new());
                }
                read_db(path)
            });
            (repo.clone(), outcome)
        });

        let mut entries: HashMap<String, (String, DescEntry)> = HashMap::new();
        let mut errors = Vec::new();
        for (repo, result) in results {
            if cancel::cancelled() {
                break;
            }
            match result {
                Ok(db_entries) => {
                    for entry in db_entries {
                        if let Some(name) = entry.get_one("NAME") {
                            entries.entry(name).or_insert_with(|| (repo.clone(), entry));
                        }
                    }
                }
                Err(err) => errors.push(format!("{}: {}", repo, err)),
            }
        }
        (entries, errors)
    }

    fn collect_available(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, String> {
        // `pacman -Slq` gives pacman's package names (repeated per repository).
        // The package identity is the name; cache one row per name. Repository
        // resolution is left to pacman and is shown on demand with -Sp.
        let (dbpath, _guard) = self.scratch_for_read();
        let args = self.with_dbpath(&["-Slq"], dbpath.as_deref());
        let output = run_capture(&self.cfg.pacman_cmd, &args).map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(super::command_failure(
                &self.cfg.pacman_cmd,
                &["-Slq"],
                &output.status,
                &output.stderr,
            ));
        }
        let mut names: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty())
            .collect();
        names.sort();
        names.dedup();

        // Descriptive metadata for the list/cache. The confirmation table and
        // preview ask the same scratch database with `-Si`/`-Sii`.
        let (mut entries, errors) = self.sync_entries(dbpath.as_deref());

        let installed = self.installed_packages().unwrap_or_default();
        let installed_map: HashMap<String, String> =
            installed.into_iter().map(|p| (p.name, p.version)).collect();

        let mut count = 0;
        for (index, name) in names.into_iter().enumerate() {
            if index % 256 == 0 && cancel::cancelled() {
                return Err("refresh cancelled".to_string());
            }
            let mut pkg = entries
                .remove(&name)
                .and_then(|(_, entry)| entry_to_package_plain("", &entry))
                .unwrap_or_else(|| Package::new(BackendId::Pacman, "", "", &name, ""));
            pkg.repo.clear();
            pkg.key = crate::key::make(&BackendId::Pacman, "", "", &name);
            pkg.version.clear();
            if let Some(installed_version) = installed_map.get(&name) {
                pkg.status = Status::Installed;
                pkg.version = installed_version.clone();
                pkg.installed_version = Some(installed_version.clone());
            }
            count += 1;
            sink(pkg);
        }
        if count == 0 && !errors.is_empty() {
            return Err(errors.join("; "));
        }
        Ok(count)
    }

    fn collect_installed(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, String> {
        let packages = self.installed_packages()?;
        let count = packages.len();
        for pkg in packages {
            sink(pkg);
        }
        Ok(count)
    }

    fn collect_updates(&self, sink: &mut dyn FnMut(Package)) -> std::result::Result<usize, String> {
        // `pacman -Qu` is pacman's authoritative update answer. We do not
        // compare repository versions ourselves. When checkupdates synced a
        // scratch database, ask pacman against that database instead.
        let (dbpath, _guard) = self.scratch_for_read();
        let args = self.with_dbpath(&["-Qu"], dbpath.as_deref());
        let output = run_capture_env(
            &self.cfg.pacman_cmd,
            &args,
            &[("LC_ALL", "C".into()), ("LANG", "C".into())],
        )
        .map_err(|e| e.to_string())?;
        // pacman exits 1 with no output when there are no updates. A status-1
        // failure that printed anything is a real error, not an empty answer.
        if !output.status.success() {
            if output.status.code() == Some(1)
                && output.stdout.is_empty()
                && super::stderr_is_benign(&output.stderr)
            {
                return Ok(0);
            }
            return Err(super::command_failure(
                &self.cfg.pacman_cmd,
                &["-Qu"],
                &output.status,
                &output.stderr,
            ));
        }

        let updates = parse_updates(&String::from_utf8_lossy(&output.stdout));
        if updates.is_empty() {
            return Ok(0);
        }

        // Fill the repository for the confirmation table from the same sync
        // databases pacman used. This avoids a `pacman -Si` per update just to
        // label its source; the version still comes from `-Qu`.
        let (sync_entries, _) = self.sync_entries(dbpath.as_deref());
        let installed = self.installed_packages().unwrap_or_default();
        let mut packages = Vec::new();
        for entry in updates {
            if cancel::cancelled() {
                return Err("refresh cancelled".to_string());
            }
            let mut pkg = Package::new(BackendId::Pacman, "", "", &entry.name, &entry.to);
            pkg.key = crate::key::make(&BackendId::Pacman, "", "", &entry.name);
            pkg.status = Status::Upgrade {
                from: entry.from.clone(),
            };
            pkg.installed_version = Some(entry.from.clone());

            if let Some((repo, _)) = sync_entries.get(&entry.name) {
                pkg.repo = repo.clone();
            }
            if let Some(installed) = installed.iter().find(|p| p.name == entry.name) {
                pkg.description = installed.description.clone();
                pkg.url = installed.url.clone();
                pkg.deps = installed.deps.clone();
                pkg.provides = installed.provides.clone();
            } else if let Some((_, info)) = sync_entries.get(&entry.name) {
                pkg.description = info.get_one("DESC").unwrap_or_default();
                pkg.url = info.get_one("URL").unwrap_or_default();
            }
            packages.push(pkg);
        }
        packages.sort_by(|a, b| a.name.cmp(&b.name));
        let count = packages.len();
        for pkg in packages {
            sink(pkg);
        }
        Ok(count)
    }
}

impl Pacman {
    fn collect_plans(
        &self,
        action: Action,
        packages: &[Package],
        all: bool,
        remove_deps: bool,
    ) -> std::result::Result<Vec<Plan>, String> {
        let names = super::unique_names(packages);
        let cmd = self.cfg.pacman_cmd.clone();

        // A full sysupgrade syncs itself. Anything narrower (install, or a
        // selected update) must refresh the real database first, otherwise
        // pacman would reinstall the stale version. That is a partial upgrade
        // on a rolling release, which the flow warns about.
        let (label, argv, sync_first) = match action {
            Action::Install => {
                let Some(selected) = super::require_names(&names) else {
                    return Ok(Vec::new());
                };
                let label =
                    super::plan_label("pacman", "install", selected.len(), "package", "packages");
                let mut argv = vec![cmd, "-S".into(), "--needed".into(), "--noconfirm".into()];
                argv.push("--".into());
                argv.extend(selected.iter().cloned());
                (label, argv, true)
            }
            Action::Update if all => (
                "pacman — full system upgrade".to_string(),
                vec![cmd, "-Syu".into(), "--noconfirm".into()],
                false,
            ),
            Action::Update => {
                let Some(selected) = super::require_names(&names) else {
                    return Ok(Vec::new());
                };
                let label =
                    super::plan_label("pacman", "update", selected.len(), "package", "packages");
                let mut argv = vec![cmd, "-S".into(), "--needed".into(), "--noconfirm".into()];
                argv.push("--".into());
                argv.extend(selected.iter().cloned());
                (label, argv, true)
            }
            Action::Remove => {
                let Some(selected) = super::require_names(&names) else {
                    return Ok(Vec::new());
                };
                let label =
                    super::plan_label("pacman", "remove", selected.len(), "package", "packages");
                let mut argv = vec![
                    cmd,
                    if remove_deps { "-Rs" } else { "-R" }.into(),
                    "--noconfirm".into(),
                ];
                argv.push("--".into());
                argv.extend(selected.iter().cloned());
                (label, argv, false)
            }
        };

        let mut plans = Vec::new();
        if sync_first {
            plans.push(self.sync_plan());
        }
        plans.push(Plan::new(BackendId::Pacman, label, argv).requiring_root());
        Ok(plans)
    }
}

impl Backend for Pacman {
    fn id(&self) -> BackendId {
        BackendId::Pacman
    }

    fn is_available(&self) -> bool {
        self.cfg.pacman_db.join("local").is_dir()
            && crate::util::command_exists(&self.cfg.pacman_cmd)
    }

    fn list_available(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, BackendError> {
        self.collect_available(sink).map_err(BackendError::from)
    }

    fn list_installed(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, BackendError> {
        self.collect_installed(sink).map_err(BackendError::from)
    }

    fn list_updates(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, BackendError> {
        self.collect_updates(sink).map_err(BackendError::from)
    }

    fn preview(&self, package: &Package, installed: bool) -> Preview {
        let scratch = if installed {
            None
        } else {
            fresh_sync_db(&self.cfg.checkupdates_cmd)
        };
        let mut args = vec![if installed { "-Qi" } else { "-Sii" }.to_string()];
        if let Some(dbpath) = &scratch {
            args.push("--dbpath".into());
            args.push(dbpath.path().display().to_string());
        }
        args.push(package.name.clone());
        Preview::Command(CommandSpec {
            program: self.cfg.pacman_cmd.clone(),
            args,
        })
    }

    fn resolve_install_details(&self, packages: &mut [Package]) {
        let mut names: Vec<String> = packages
            .iter()
            .filter(|pkg| pkg.backend == BackendId::Pacman && !pkg.is_all_marker())
            .map(|pkg| pkg.name.clone())
            .filter(|name| !name.is_empty())
            .collect();
        names.sort();
        names.dedup();
        if names.is_empty() {
            return;
        }

        let dbpath = fresh_sync_db(&self.cfg.checkupdates_cmd);
        let mut resolved: HashMap<String, (String, String)> = HashMap::new();
        // Keep well below common ARG_MAX limits even for long package names.
        for batch in names.chunks(50) {
            let mut args = vec!["-Si".to_string()];
            if let Some(dbpath) = &dbpath {
                args.push("--dbpath".into());
                args.push(dbpath.path().display().to_string());
            }
            args.extend(batch.iter().cloned());
            let Ok(output) = run_capture_env(
                &self.cfg.pacman_cmd,
                &args,
                &[("LC_ALL", "C".into()), ("LANG", "C".into())],
            ) else {
                continue;
            };
            // `-Si` can print valid stanzas and still exit non-zero when one
            // name is unknown. Use whatever pacman resolved.
            if output.stdout.is_empty() {
                continue;
            }
            for (name, repo, version) in
                parse_info_stanzas(&String::from_utf8_lossy(&output.stdout))
            {
                // pacman installs the first matching repository (the highest
                // priority one); keep that stanza instead of the last.
                resolved.entry(name).or_insert((repo, version));
            }
        }

        for pkg in packages.iter_mut() {
            if pkg.backend != BackendId::Pacman || pkg.is_all_marker() {
                continue;
            }
            if let Some((repo, version)) = resolved.get(&pkg.name) {
                pkg.repo = repo.clone();
                if !version.is_empty() {
                    pkg.version = version.clone();
                }
            }
        }
    }

    fn plans(
        &self,
        action: Action,
        packages: &[Package],
        all: bool,
        remove_deps: bool,
    ) -> std::result::Result<Vec<Plan>, BackendError> {
        self.collect_plans(action, packages, all, remove_deps)
            .map_err(BackendError::from)
    }

    fn root_refresh(&self, mode: Mode) -> Option<RefreshRequest> {
        if !matches!(mode, Mode::Available | Mode::Updates) {
            return None;
        }
        if command_exists(&self.cfg.checkupdates_cmd) {
            return None;
        }
        Some(RefreshRequest::root(
            BackendId::Pacman,
            format!("{} — refresh package databases", self.cfg.pacman_cmd),
            vec![self.cfg.pacman_cmd.clone(), "-Sy".into()],
        ))
    }

    fn metadata_note(&self, mode: Mode) -> Option<String> {
        if !matches!(mode, Mode::Available | Mode::Updates) {
            return None;
        }
        self.scratch.get().map(|scratch| {
            if self.scratch_fallback.load(Ordering::SeqCst) {
                format!(
                    "{}; scratch database was busy, so local metadata was used",
                    scratch.note
                )
            } else {
                scratch.note.clone()
            }
        })
    }

    fn metadata_failed(&self, mode: Mode) -> bool {
        if !matches!(mode, Mode::Available | Mode::Updates) {
            return false;
        }
        // A missing `checkupdates` is not a failed rootless refresh: the
        // privileged `pacman -Sy` path may have refreshed the real database,
        // and the refresh policy records whether that happened. A failed
        // `checkupdates` (or an unusable scratch directory) leaves no fresh
        // scratch database, so the listing fell back to local metadata.
        self.scratch_fallback.load(Ordering::SeqCst)
            || self
                .scratch
                .get()
                .is_some_and(|scratch| scratch.metadata_failed)
    }
}

#[derive(Debug, Clone, Default)]
pub struct DescEntry {
    fields: BTreeMap<String, Vec<String>>,
}

impl DescEntry {
    pub fn get_one(&self, key: &str) -> Option<String> {
        self.fields
            .get(key)
            .and_then(|values| values.first())
            .cloned()
    }

    pub fn get_all(&self, key: &str) -> Vec<String> {
        self.fields.get(key).cloned().unwrap_or_default()
    }

    pub fn get_u64(&self, key: &str) -> u64 {
        self.get_one(key)
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0)
    }

    pub fn get_i64(&self, key: &str) -> i64 {
        self.get_one(key)
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0)
    }
}

pub fn parse_desc(text: &str) -> DescEntry {
    let mut entry = DescEntry::default();
    let mut current: Option<String> = None;
    for line in text.lines() {
        if line.starts_with('%') && line.ends_with('%') && line.len() > 2 {
            let key = line[1..line.len() - 1].to_string();
            entry.fields.entry(key.clone()).or_default();
            current = Some(key);
        } else if line.trim().is_empty() {
            current = None;
        } else if let Some(key) = &current {
            entry
                .fields
                .entry(key.clone())
                .or_default()
                .push(line.trim_end().to_string());
        }
    }
    entry
}

pub fn read_db(path: &Path) -> std::result::Result<Vec<DescEntry>, String> {
    let file = File::open(path).map_err(|e| format!("cannot open {}: {}", path.display(), e))?;
    read_db_reader(file, &path.display().to_string())
}

/// Parse a pacman sync database from memory. Used by the fuzz targets.
pub fn parse_db_bytes(bytes: &[u8]) -> std::result::Result<Vec<DescEntry>, String> {
    read_db_reader(Cursor::new(bytes), "<memory>")
}

fn read_db_reader<'a, R: Read + Seek + 'a>(
    mut file: R,
    label: &str,
) -> std::result::Result<Vec<DescEntry>, String> {
    let mut magic = [0u8; 8];
    let read = file.read(&mut magic).unwrap_or(0);
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("cannot seek {}: {}", label, e))?;

    let reader: Box<dyn Read + 'a> = if read >= 2 && magic[..2] == [0x1f, 0x8b] {
        Box::new(GzDecoder::new(file))
    } else if read >= 4 && magic[..4] == [0x28, 0xb5, 0x2f, 0xfd] {
        Box::new(
            zstd::stream::read::Decoder::new(file)
                .map_err(|e| format!("cannot open zstd {}: {}", label, e))?,
        )
    } else {
        // Plain tar: verify the ustar magic at offset 257 before treating it
        // as an uncompressed archive.
        let mut header = [0u8; 262];
        let n = file.read(&mut header).unwrap_or(0);
        file.seek(SeekFrom::Start(0))
            .map_err(|e| format!("cannot seek {}: {}", label, e))?;
        if n >= 262 && &header[257..262] == b"ustar" {
            Box::new(file)
        } else {
            return Err(format!(
                "unsupported or corrupt package database {} (unknown compression)",
                label
            ));
        }
    };

    let mut archive = Archive::new(reader);
    let mut entries = Vec::new();
    let iter = archive
        .entries()
        .map_err(|e| format!("cannot read archive {}: {}", label, e))?;
    for entry in iter {
        let mut entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let inner = match entry.path() {
            Ok(path) => path.to_path_buf(),
            Err(_) => continue,
        };
        if inner.file_name().and_then(|name| name.to_str()) != Some("desc") {
            continue;
        }
        let mut text = String::new();
        if entry.read_to_string(&mut text).is_ok() {
            let parsed = parse_desc(&text);
            if parsed.get_one("NAME").is_some() {
                entries.push(parsed);
            }
        }
    }
    Ok(entries)
}

/// One row from `pacman -Qu` / `checkupdates` (`name from -> to`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateEntry {
    pub name: String,
    pub from: String,
    pub to: String,
}

/// Parse the update lines printed by pacman. Lines containing `[` are
/// IgnorePkg markers and are skipped, matching `checkupdates`.
pub fn parse_updates(text: &str) -> Vec<UpdateEntry> {
    let mut updates = Vec::new();
    for line in text.lines() {
        if line.contains('[') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 4 || fields[2] != "->" {
            continue;
        }
        updates.push(UpdateEntry {
            name: fields[0].to_string(),
            from: fields[1].to_string(),
            to: fields[3].to_string(),
        });
    }
    updates
}

/// Parse the `Key : Value` stanzas printed by `pacman -Si`.
///
/// Returns `(name, repository, version)` for every complete stanza. When a
/// name occurs in more than one repository, callers keep the first stanza,
/// matching pacman's repository priority.
pub fn parse_info_stanzas(output: &str) -> Vec<(String, String, String)> {
    let mut resolved = Vec::new();
    let mut name = None;
    let mut repo = None;
    let mut version = None;
    for line in output.lines() {
        if line.trim().is_empty() {
            if let Some(name) = name.take() {
                resolved.push((
                    name,
                    repo.take().unwrap_or_default(),
                    version.take().unwrap_or_default(),
                ));
            }
            repo = None;
            version = None;
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim() {
            "Name" => name = Some(value.trim().to_string()),
            "Repository" => repo = Some(value.trim().to_string()),
            "Version" => version = Some(value.trim().to_string()),
            _ => {}
        }
    }
    if let Some(name) = name {
        resolved.push((name, repo.unwrap_or_default(), version.unwrap_or_default()));
    }
    resolved
}

fn entry_to_package_plain(repo: &str, entry: &DescEntry) -> Option<Package> {
    let name = entry.get_one("NAME")?;
    let version = entry.get_one("VERSION")?;
    let mut pkg = Package::new(BackendId::Pacman, repo, "", name, version);
    pkg.description = entry.get_one("DESC").unwrap_or_default();
    pkg.url = entry.get_one("URL").unwrap_or_default();
    pkg.download_size = entry.get_u64("CSIZE");
    pkg.installed_size = entry.get_u64("ISIZE");
    pkg.deps = entry.get_all("DEPENDS");
    pkg.provides = entry.get_all("PROVIDES");
    pkg.license = entry.get_all("LICENSE").join(" ");
    pkg.arch = entry.get_one("ARCH").unwrap_or_default();
    pkg.packager = entry.get_one("PACKAGER").unwrap_or_default();
    pkg.build_date = entry.get_i64("BUILDDATE");
    if let Some(base) = entry.get_one("BASE")
        && base != pkg.name
    {
        pkg.extra.push(("Base package".into(), base));
    }
    if let Some(filename) = entry.get_one("FILENAME") {
        pkg.extra.push(("Filename".into(), filename));
    }
    let replaces = entry.get_all("REPLACES");
    if !replaces.is_empty() {
        pkg.extra.push(("Replaces".into(), replaces.join(" ")));
    }
    let conflicts = entry.get_all("CONFLICTS");
    if !conflicts.is_empty() {
        pkg.extra.push(("Conflicts".into(), conflicts.join(" ")));
    }
    let optdeps = entry.get_all("OPTDEPENDS");
    if !optdeps.is_empty() {
        pkg.extra
            .push(("Optional deps".into(), truncate(&optdeps.join(", "), 400)));
    }
    Some(pkg)
}

/// Read every installed package from pacman's local database.
pub fn read_installed(db: &Path) -> std::result::Result<Vec<Package>, String> {
    let local = db.join("local");
    let entries = match std::fs::read_dir(&local) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(format!("cannot read {}: {}", local.display(), err)),
    };
    let mut packages = Vec::new();
    for entry in entries.flatten() {
        let desc = entry.path().join("desc");
        if !desc.is_file() {
            continue;
        }
        let text = match std::fs::read_to_string(&desc) {
            Ok(text) => text,
            Err(_) => continue,
        };
        let parsed = parse_desc(&text);
        let Some(name) = parsed.get_one("NAME") else {
            continue;
        };
        let Some(version) = parsed.get_one("VERSION") else {
            continue;
        };
        let mut pkg = Package::new(BackendId::Pacman, "local", "", name, &version);
        pkg.status = Status::Installed;
        pkg.installed_version = Some(version);
        pkg.description = parsed.get_one("DESC").unwrap_or_default();
        pkg.url = parsed.get_one("URL").unwrap_or_default();
        pkg.installed_size = parsed.get_u64("SIZE");
        pkg.deps = parsed.get_all("DEPENDS");
        pkg.provides = parsed.get_all("PROVIDES");
        pkg.license = parsed.get_all("LICENSE").join(" ");
        pkg.arch = parsed.get_one("ARCH").unwrap_or_default();
        pkg.packager = parsed.get_one("PACKAGER").unwrap_or_default();
        pkg.build_date = parsed.get_i64("BUILDDATE");
        if let Some(reason) = parsed.get_one("REASON") {
            let label = if reason == "1" {
                "dependency"
            } else {
                "explicit"
            };
            pkg.extra.push(("Install reason".into(), label.to_string()));
        }
        let install_date = parsed.get_i64("INSTALLDATE");
        if install_date > 0 {
            pkg.extra
                .push(("Install date".into(), format_timestamp(install_date)));
        }
        packages.push(pkg);
    }
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(packages)
}

/// Installed package names, used by the AUR backend to flag installed entries.
pub fn installed_versions(db: &Path) -> HashMap<String, String> {
    read_installed(db)
        .unwrap_or_default()
        .into_iter()
        .map(|p| (p.name, p.version))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn scratch_lock_serializes_waiters() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let in_use = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let dir = dir.path().to_path_buf();
            let in_use = in_use.clone();
            let maximum = maximum.clone();
            handles.push(std::thread::spawn(move || {
                let token = CancelToken::new();
                let _lock = lock_scratch(&dir, &token).expect("scratch lock");
                let current = in_use.fetch_add(1, Ordering::SeqCst) + 1;
                maximum.fetch_max(current, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(30));
                in_use.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(
            maximum.load(Ordering::SeqCst),
            1,
            "checkupdates lock holders overlapped"
        );
    }

    #[test]
    fn parses_desc() {
        let text = "%NAME%\nfoo\n\n%VERSION%\n1.0-1\n\n%DESC%\nA test package\n\n%DEPENDS%\nglibc\nlibfoo\n\n%CSIZE%\n123\n";
        let entry = parse_desc(text);
        assert_eq!(entry.get_one("NAME").as_deref(), Some("foo"));
        assert_eq!(entry.get_one("VERSION").as_deref(), Some("1.0-1"));
        assert_eq!(entry.get_all("DEPENDS"), vec!["glibc", "libfoo"]);
        assert_eq!(entry.get_u64("CSIZE"), 123);
    }

    #[test]
    fn multiple_repositories_keep_the_first_info_stanza() {
        let output = "Repository      : cachyos-extra-znver4\nName            : 0ad\nVersion         : 0.28.0-3.1\n\nRepository      : extra\nName            : 0ad\nVersion         : 0.28.0-3\n\n";
        let stanzas = parse_info_stanzas(output);
        assert_eq!(stanzas.len(), 2);
        assert_eq!(stanzas[0].1, "cachyos-extra-znver4");
        assert_eq!(stanzas[0].2, "0.28.0-3.1");
    }
}
