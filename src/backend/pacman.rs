// SPDX-License-Identifier: GPL-2.0-only

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use super::{
    Action, Backend, BackendError, CommandSpec, PacmanConfig, Plan, Preview, RefreshRequest,
};
use crate::cache::Mode;
use crate::cancel;
use crate::model::{BackendId, Package, Status};
use crate::util::{command_exists, parallel_map, run_capture, run_capture_env};

mod db;
mod installed;
mod scratch;
mod updates;

pub use db::{DescEntry, parse_db_bytes, parse_desc, read_db};
pub use installed::{installed_versions, read_installed};
pub use scratch::{ScratchDb, fresh_sync_db};
pub use updates::{UpdateEntry, parse_info_stanzas, parse_updates};

use db::entry_to_package_plain;
use scratch::{ScratchState, sync_dbs_in};

#[derive(Clone, Debug)]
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

        // Descriptive metadata for the list/cache. The confirmation summary and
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

        // Fill the repository for the confirmation summary from the same sync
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
        // Keep the scratch-database guard alive until the preview command has
        // finished reading it. Returning a bare `CommandSpec` used to drop the
        // guard here, letting a concurrent `checkupdates` rewrite the database.
        let spec = match scratch {
            Some(scratch) => CommandSpec::guarded(self.cfg.pacman_cmd.clone(), args, scratch),
            None => CommandSpec::new(self.cfg.pacman_cmd.clone(), args),
        };
        Preview::Command(spec)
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
