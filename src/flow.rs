// SPDX-License-Identifier: GPL-2.0-only

use std::collections::HashSet;
use std::io::{self, IsTerminal, Write};
use std::process::{Command, Stdio};

use crate::backend::{Action, Config, Manager, Plan};
use crate::cache::{self, Mode};
use crate::error::{AppError, Result};
use crate::model::{BackendId, Package};
use crate::output::Out;
use crate::picker::{self, PickerOptions};
use crate::sudo;
use crate::util::{count_label, is_root, render_argv, truncate};

mod commands;
mod refresh;
mod report;
mod resolve;

pub use commands::{cache_clear, cache_info, cache_path, cache_refresh, list, search};
use refresh::{no_backend_error, no_cache_error, refresh_and_cache, refresh_policy_for};
use report::{JsonCommand, JsonResult, cap};

#[derive(Clone, Debug)]
pub struct Options {
    pub yes: bool,
    pub dry_run: bool,
    pub json: bool,
    pub quiet: bool,
    pub no_refresh: bool,
    pub refresh_timeout: u64,
}

/// How much network work a cache rebuild may do on its own.
///
/// Automatic refreshes (background picker refresh, implicit cache builds) only
/// run rootless metadata queries. Explicit refreshes (`cache refresh`,
/// `--refresh`, and the empty/missing update case) may explain that some
/// backends need sudo and ask for it once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshPolicy {
    Automatic,
    Explicit,
}

pub struct App {
    pub manager: Manager,
    pub out: Out,
    pub opts: Options,
    pub config: Config,
}

impl App {
    pub fn new(config: Config, opts: Options) -> Self {
        let manager = Manager::detect(config.clone());
        let out = Out::new(opts.json, opts.quiet);
        Self {
            manager,
            out,
            opts,
            config,
        }
    }
}

pub fn install(app: &App, names: Vec<String>) -> Result<i32> {
    let action = Action::Install;
    let mode = Mode::Available;
    warn_unavailable_backends(app);
    let packages = if names.is_empty() {
        match pick_packages(app, action, mode)? {
            Some(packages) => packages,
            None => return Ok(130),
        }
    } else {
        let resolved = resolve::resolve_names(app, action, mode, &names)?;
        if resolved.is_empty() {
            return finish_without_action(
                app,
                action,
                &[],
                false,
                "No matching packages found. Nothing to do.",
            );
        }
        resolved
    };
    if packages.is_empty() {
        return finish_without_action(
            app,
            action,
            &[],
            false,
            "No packages are available for the enabled backends.",
        );
    }
    ActionRunner::new(app, action).run(packages)
}

pub fn update(app: &App, names: Vec<String>, all_flag: bool) -> Result<i32> {
    let action = Action::Update;
    let mode = Mode::Updates;
    let all = all_flag || (names.len() == 1 && names[0] == "all");
    let names = if all { Vec::new() } else { names };
    warn_unavailable_backends(app);

    if all {
        if app.manager.ids().is_empty() {
            return Err(AppError::new(
                "no enabled package manager backend is available; check --backend/FZPM_BACKENDS and that the manager is installed",
            ));
        }
        // A full upgrade refreshes the managers' metadata itself. Rebuilding
        // the update cache first would only duplicate the mirror traffic.
        let UpdateCacheState { packages, notice } = update_cache_state(app);
        return ActionRunner::new(app, action)
            .all()
            .with_update_notice(notice)
            .run(packages);
    }

    if names.is_empty() {
        match pick_packages(app, action, mode)? {
            Some(packages) => {
                let all = packages.iter().any(|p| p.is_all_marker());
                if all {
                    // The cached rows are display-only here; the full upgrade
                    // asks the managers for fresh metadata.
                    let UpdateCacheState { packages, notice } = update_cache_state(app);
                    return ActionRunner::new(app, action)
                        .all()
                        .with_update_notice(notice)
                        .run(packages);
                }
                ActionRunner::new(app, action).run(packages)
            }
            None => Ok(130),
        }
    } else {
        let resolved = resolve::resolve_names(app, action, mode, &names)?;
        if resolved.is_empty() {
            return finish_without_action(
                app,
                action,
                &[],
                false,
                "No matching updates found. Nothing to do.",
            );
        }
        ActionRunner::new(app, action).run(resolved)
    }
}

pub fn remove(app: &App, names: Vec<String>, autoremove: bool) -> Result<i32> {
    let action = Action::Remove;
    let mode = Mode::Installed;
    warn_unavailable_backends(app);
    let packages = if names.is_empty() {
        match pick_packages(app, action, mode)? {
            Some(packages) => packages,
            None => return Ok(130),
        }
    } else {
        let resolved = resolve::resolve_names(app, action, mode, &names)?;
        if resolved.is_empty() {
            return finish_without_action(
                app,
                action,
                &[],
                false,
                "No matching installed packages found.",
            );
        }
        resolved
    };
    if packages.is_empty() {
        return finish_without_action(
            app,
            action,
            &[],
            false,
            "No installed packages were found for the enabled backends.",
        );
    }
    let removal = if autoremove {
        RemovalMode::RemoveUnused
    } else {
        RemovalMode::KeepDependencies
    };
    ActionRunner::new(app, action)
        .removal(removal)
        .run(packages)
}

/// Warn when a multi-backend request explicitly includes something that is not
/// installed, since detection would otherwise silently narrow the action.
pub(super) fn warn_unavailable_backends(app: &App) {
    for id in app.manager.unavailable_enabled() {
        app.out.warn(format!(
            "the {} backend was requested but is not available on this system; skipping it",
            id.label()
        ));
    }
}

/// Whether a mode has a cache that can answer for the backends this invocation
/// actually handles.
///
/// An empty index is usable when the metadata shows that those backends were
/// refreshed: "no packages" is a valid answer, not a missing cache. A cache
/// with rows only from disabled or unavailable backends is not usable for a
/// different view even though the file exists.
fn cache_is_usable(app: &App, mode: Mode) -> bool {
    // One locked snapshot read keeps the coherence verdict, index and backend
    // statistics from different writers from being combined.
    let state = cache::Snapshot::read(mode, cache::Validation::Index);
    let visible_empty = !state
        .index
        .iter()
        .any(|entry| app.manager.allows_key(&entry.key));
    let fresh = state
        .meta
        .as_ref()
        .is_some_and(|meta| app.manager.backends_are_fresh(meta));
    state.coherent && (!visible_empty || fresh)
}

/// Explain why an empty view cannot be presented as a current result.
pub(super) fn stale_empty_view_error(app: &App, mode: Mode) -> Option<AppError> {
    if !app.manager.is_stale(mode) && !app.manager.metadata_is_stale(mode) {
        return None;
    }
    let cache = if mode == Mode::Updates {
        "update"
    } else {
        mode.name()
    };
    let details = stale_view_details(app, mode);
    let no_sudo = no_sudo_blocks_refresh(app, mode);
    // A failed rootless refresh (for example checkupdates or the AUR name
    // cache) is not fixed by repeating the same command. Name the privileged
    // fallback so the suggested retry is not an endless loop.
    let fallback = if app.manager.metadata_is_stale(mode) {
        "; if a rootless metadata refresh fell back to local data, fix that command or run the equivalent privileged refresh as root (`pacman -Sy`, `apt-get update` or `dnf makecache --refresh`) and retry"
    } else {
        ""
    };
    Some(if app.opts.no_refresh {
        let remedy = if no_sudo {
            format!(
                "remove --no-refresh and unset FZPM_NO_SUDO (or refresh the metadata as root), then run `fzpm cache refresh --mode {}`",
                mode.name()
            )
        } else {
            format!("run `fzpm cache refresh --mode {}` first", mode.name())
        };
        AppError::usage(format!(
            "the {cache} cache is empty but stale or its metadata was not refreshed and --no-refresh was given{details}; {remedy}{fallback}"
        ))
    } else if no_sudo {
        AppError::new(format!(
            "the {cache} cache is empty and incomplete because at least one backend did not refresh successfully or its metadata refresh was skipped{details}; FZPM_NO_SUDO is set, so a refresh cannot escalate; unset it (or refresh the metadata as root), then run `fzpm cache refresh --mode {}` and retry{fallback}",
            mode.name()
        ))
    } else {
        AppError::new(format!(
            "the {cache} cache is empty and incomplete because at least one backend did not refresh successfully or its metadata refresh was skipped{details}; run `fzpm cache refresh --mode {}` and retry{fallback}",
            mode.name()
        ))
    })
}

/// Whether disabling sudo prevents a required privileged refresh for this
/// empty view. Used only to avoid recommending a command that would skip the
/// same refresh again.
fn no_sudo_blocks_refresh(app: &App, mode: Mode) -> bool {
    !is_root() && app.config.global.no_sudo && !app.manager.root_refreshes(mode).is_empty()
}

/// The per-backend reason for an empty view, when the cache metadata has one.
fn stale_view_details(app: &App, mode: Mode) -> String {
    let Some(meta) = cache::load_meta(mode) else {
        return String::new();
    };
    let mut reasons = Vec::new();
    for id in app.manager.ids() {
        match meta
            .backends
            .iter()
            .find(|stat| stat.backend == id.as_str())
        {
            Some(stat) if !stat.is_fresh() || stat.metadata_is_stale() => {
                let reason = stat
                    .error
                    .as_deref()
                    .or(stat.note.as_deref())
                    .map(str::trim)
                    .filter(|reason| !reason.is_empty())
                    .unwrap_or("no current result");
                reasons.push(format!(
                    "{}: {}",
                    stat.backend,
                    truncate(&crate::util::one_line(reason), 160)
                ));
            }
            None => reasons.push(format!("{}: no current statistic", id.as_str())),
            Some(_) => {}
        }
    }
    if reasons.is_empty() {
        String::new()
    } else {
        format!(" ({})", reasons.join("; "))
    }
}

struct PreparedPicker {
    refreshed: bool,
    index: Vec<cache::IndexEntry>,
}

fn visible_index_from(
    snapshot: Option<Vec<cache::IndexEntry>>,
    manager: &crate::backend::Manager,
) -> Vec<cache::IndexEntry> {
    snapshot
        .map(|index| {
            index
                .into_iter()
                .filter(|entry| manager.allows_key(&entry.key))
                .collect()
        })
        .unwrap_or_default()
}

/// Make sure the picker has something to show, refreshing synchronously when
/// the cache is missing or the enabled/available view would be empty.
///
/// The validated index is returned so the picker does not re-read and re-hash
/// it immediately afterwards.
fn prepare_picker_cache(app: &App, mode: Mode) -> Result<PreparedPicker> {
    let loaded = cache::load_index_coherent(mode);
    let have_snapshot = loaded.is_some();
    let mut index = visible_index_from(loaded, &app.manager);
    let usable = have_snapshot && (!index.is_empty() || app.manager.cache_has_backends(mode));
    let visible_empty = index.is_empty();
    // An empty view is rebuilt when it is stale, and the update view is rebuilt
    // even when its snapshot is fresh: the point of the update picker is to
    // discover new updates, and that may require the explicit sudo policy.
    let needs_refresh =
        !usable || (visible_empty && (mode == Mode::Updates || app.manager.is_stale(mode)));
    if !needs_refresh {
        return Ok(PreparedPicker {
            refreshed: false,
            index,
        });
    }
    if app.opts.dry_run {
        // A dry run must not execute package-manager queries or rewrite the
        // cache; use what is already there, or explain that it is missing.
        if !usable {
            return if app.manager.ids().is_empty() {
                Err(no_backend_error())
            } else {
                Err(AppError::usage(format!(
                    "the {} cache has no usable data and --dry-run does not refresh it; run `fzpm cache refresh --mode {}` first",
                    mode.name(),
                    mode.name()
                )))
            };
        }
        if mode == Mode::Updates && visible_empty && !app.opts.no_refresh {
            if app.manager.is_stale(mode) || app.manager.metadata_is_stale(mode) {
                return Err(AppError::usage(
                    "the cached update view is empty and stale, and --dry-run does not refresh it; re-run without --dry-run to refresh",
                ));
            }
            // A fresh empty view can be reported, but the dry run still did not
            // check the network for new updates.
            app.out.warn(
                "the cached update view is empty; --dry-run does not check for new updates (remove --dry-run to refresh)",
            );
        }
        return Ok(PreparedPicker {
            refreshed: false,
            index,
        });
    }
    if app.opts.no_refresh {
        if !usable {
            return Err(no_cache_error(app, mode));
        }
        return Ok(PreparedPicker {
            refreshed: false,
            index,
        });
    }
    let policy = if mode == Mode::Updates {
        refresh_policy_for(app, mode)
    } else {
        RefreshPolicy::Automatic
    };
    refresh_and_cache(app, mode, policy)?;
    index = visible_index_from(cache::load_index_coherent(mode), &app.manager);
    Ok(PreparedPicker {
        refreshed: true,
        index,
    })
}

/// Open the picker and turn its selection into packages.
///
/// `Ok(None)` means the user cancelled or selected nothing.
fn pick_packages(app: &App, action: Action, mode: Mode) -> Result<Option<Vec<Package>>> {
    let prepared = prepare_picker_cache(app, mode)?;
    if prepared.index.is_empty() {
        // An empty view is only trustworthy when every enabled backend has a
        // current statistic. A failed or skipped refresh leaves the cache
        // stale, and claiming there is nothing to do would hide the backends
        // that could not be checked.
        if let Some(err) = stale_empty_view_error(app, mode) {
            return Err(err);
        }
        // These caches were just refreshed and are genuinely empty. That is a
        // completed no-op, not a stale-cache error; the action-specific
        // callers print the precise message and exit 0.
        return Ok(Some(Vec::new()));
    }

    let options = PickerOptions {
        mode,
        show_all: mode == Mode::Updates,
        refresh: !prepared.refreshed && !app.opts.no_refresh && !app.opts.dry_run,
        refresh_timeout: app.opts.refresh_timeout,
    };
    let outcome = picker::pick(&app.manager, &options, prepared.index)?;
    let _root_lock = match cache::RootLock::acquire(false) {
        Ok(lock) => Some(lock),
        Err(err) => {
            app.out.warn(format!(
                "could not acquire the fzpm cache lock ({err}); reading without it"
            ));
            None
        }
    };
    for error in &outcome.errors {
        app.out.warn(crate::util::one_line(error));
    }
    if app.manager.is_stale(mode) {
        app.out.warn(format!(
            "the {} cache is stale; the shown rows may be outdated and will be retried",
            mode.name()
        ));
    } else if app.manager.metadata_is_stale(mode) {
        app.out.warn(format!(
            "the {} cache used metadata that was not refreshed successfully; the shown rows may be incomplete",
            mode.name()
        ));
    }
    if options.refresh && !outcome.cache_written && !outcome.cancelled {
        app.out
            .warn("the cache refresh did not finish; the previous cache will be reused");
    }
    if outcome.cancelled || (outcome.selected_keys.is_empty() && !outcome.all_selected) {
        print_cancelled(app, action)?;
        return Ok(None);
    }
    if outcome.all_selected {
        return Ok(Some(vec![Package::all_marker()]));
    }

    let mut packages = Vec::new();
    let mut seen = HashSet::new();
    for key in &outcome.selected_keys {
        let pkg = outcome
            .packages
            .get(key)
            .cloned()
            .or_else(|| cache::lookup_in_mode(mode, key))
            .or_else(|| cache::lookup(key));
        match pkg {
            Some(pkg) => {
                if seen.insert(pkg.key.clone()) {
                    packages.push(pkg);
                }
            }
            None => {
                return Err(AppError::new(format!(
                    "selected package {key} could not be resolved from the cache; the cache may have been cleared"
                )));
            }
        }
    }
    if packages.is_empty() && !outcome.selected_keys.is_empty() {
        return Err(AppError::new(
            "the selected packages could not be resolved from the cache",
        ));
    }
    Ok(Some(packages))
}

fn print_cancelled(app: &App, action: Action) -> Result<()> {
    let message = match action {
        Action::Install => "Installation cancelled. Nothing was installed.",
        Action::Update => "Update cancelled. Nothing was changed.",
        Action::Remove => "Removal cancelled. Nothing was removed.",
    };
    app.out.info(message);
    let mut result = JsonResult::for_action(action, &[], false);
    result.dry_run = app.opts.dry_run;
    result.message = Some(message.to_string());
    result.exit_code = 130;
    app.out.print_json(&result)?;
    Ok(())
}

/// A single read of the update cache used for both the full-upgrade table and
/// its warnings.
///
/// Loading the metadata once keeps the displayed rows, the "stale" warning and
/// the "incomplete" warning describing the same snapshot even if another
/// process refreshes the cache concurrently.
struct UpdateCacheState {
    packages: Vec<Package>,
    notice: UpdateCacheNotice,
}

#[derive(Clone, Copy, Debug, Default)]
struct UpdateCacheNotice {
    /// A later action invalidated the cached rows, so they are hidden.
    stale: bool,
    /// A backend was listed without its required privileged metadata refresh.
    metadata_stale: bool,
    /// An enabled backend has no current error-free statistic.
    incomplete: bool,
    /// The update cache exists but is not a coherent snapshot, so its table is
    /// hidden until the full upgrade or a refresh rebuilds it.
    unusable: bool,
}

/// Cached update rows limited to the backends the current invocation allows.
///
/// A generation mismatch means an action that started a command superseded the whole
/// snapshot, so none of its rows are shown. A failed backend is different: its
/// error statistic makes the view stale for retrying, but rows from the
/// backends that did refresh successfully are still useful. The notice tells
/// the caller which warning to print.
fn update_cache_state(app: &App) -> UpdateCacheState {
    let Some(snapshot) = cache::load_update_snapshot() else {
        return UpdateCacheState {
            packages: Vec::new(),
            notice: UpdateCacheNotice {
                unusable: cache::has_cache_data(Mode::Updates),
                ..UpdateCacheNotice::default()
            },
        };
    };
    let generation = snapshot.generation.clone();
    let meta = snapshot
        .meta
        .expect("a coherent update snapshot has metadata");
    // A generation mismatch always hides the rows, but a snapshot with no
    // rows in the selected view has nothing to hide, so it does not warn.
    let generation_stale = meta.generation != generation || generation != cache::generation();
    let cached = snapshot.packages;
    let stale = generation_stale && cached.iter().any(|pkg| app.manager.allows(&pkg.backend));
    let ids = app.manager.ids();
    let health = crate::stat::CacheHealth::new(true, true, generation_stale, Some(&meta));
    let incomplete = !health.missing(&ids).is_empty();
    let metadata_stale = health.any_metadata_stale(&ids);
    let packages = if generation_stale {
        Vec::new()
    } else {
        cached
            .into_iter()
            .filter(|pkg| app.manager.allows(&pkg.backend) && health.is_fresh(&pkg.backend))
            .collect()
    };
    UpdateCacheState {
        packages,
        notice: UpdateCacheNotice {
            stale,
            metadata_stale,
            incomplete,
            unusable: false,
        },
    }
}

/// Cache index rows limited to the backends the current invocation handles.
fn visible_index(app: &App, mode: Mode) -> Vec<cache::IndexEntry> {
    cache::load_index(mode)
        .into_iter()
        .filter(|entry| app.manager.allows_key(&entry.key))
        .collect()
}

/// Finish a command that had nothing to change, including in `--json` mode.
///
/// Every action termination path must emit exactly one JSON result so
/// automation never has to distinguish "no output" from a crash.
fn finish_without_action(
    app: &App,
    action: Action,
    packages: &[Package],
    all: bool,
    message: &str,
) -> Result<i32> {
    app.out.essential(message);
    let mut result = JsonResult::for_action(action, packages, all);
    result.accepted = true;
    result.success = true;
    result.dry_run = app.opts.dry_run;
    result.message = Some(message.to_string());
    app.out.print_json(&result)?;
    Ok(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Selection {
    Selected,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemovalMode {
    KeepDependencies,
    RemoveUnused,
}

/// One action request, with its selection and removal semantics made
/// explicit instead of hidden in boolean arguments.
struct ActionRunner<'a> {
    app: &'a App,
    action: Action,
    selection: Selection,
    removal: RemovalMode,
    update_notice: Option<UpdateCacheNotice>,
}

impl<'a> ActionRunner<'a> {
    fn new(app: &'a App, action: Action) -> Self {
        Self {
            app,
            action,
            selection: Selection::Selected,
            removal: RemovalMode::KeepDependencies,
            update_notice: None,
        }
    }

    fn all(mut self) -> Self {
        self.selection = Selection::All;
        self
    }

    fn with_update_notice(mut self, notice: UpdateCacheNotice) -> Self {
        self.update_notice = Some(notice);
        self
    }

    fn removal(mut self, mode: RemovalMode) -> Self {
        self.removal = mode;
        self
    }

    fn run(self, mut packages: Vec<Package>) -> Result<i32> {
        let all = self.selection == Selection::All;
        let remove_deps = self.removal == RemovalMode::RemoveUnused;
        if packages.is_empty() && !all {
            // The update picker reports an empty view through this path; keep
            // the message specific instead of adding a second "Nothing to do."
            let message = empty_packages_message(self.app, self.action);
            return finish_without_action(self.app, self.action, &packages, all, message);
        }
        prepare_packages(self.app, self.action, all, &mut packages);
        let plans = self
            .app
            .manager
            .plans(self.action, &packages, all, remove_deps)?;
        if plans.is_empty() {
            let message = if self.action == Action::Update && all {
                "No upgrade commands are needed for the enabled backends."
            } else {
                "No commands to run. Nothing to do."
            };
            return finish_without_action(self.app, self.action, &packages, all, message);
        }
        execute_action(
            self.app,
            self.action,
            all,
            &packages,
            &plans,
            self.update_notice,
            remove_deps,
        )
    }
}

fn empty_packages_message(app: &App, action: Action) -> &'static str {
    match action {
        Action::Update if app.manager.has(&BackendId::Flatpak) => {
            "No application updates available. Run `fzpm update --all` to apply Flatpak runtime updates."
        }
        Action::Update => "No updates available.",
        _ => "Nothing to do.",
    }
}

/// Enrich install rows and warn about a selective pacman/AUR upgrade.
fn prepare_packages(app: &App, action: Action, all: bool, packages: &mut [Package]) {
    // Update rows already carry the manager's old/new versions and source.
    // Re-querying `pacman -Si` for every one was the main reason an update with
    // many packages crawled before the confirmation table. Installs still
    // resolve names in one batched call per backend.
    if action == Action::Install {
        crate::backend::resolve_install_details(&app.config, packages);
    }
    if action == Action::Update
        && !all
        && packages
            .iter()
            .any(|pkg| matches!(pkg.backend, BackendId::Pacman | BackendId::Aur))
    {
        app.out.warn(
            "selective upgrades leave a rolling-release system partially upgraded; selecting ALL is safer",
        );
    }
}

/// Describe, confirm, authenticate and execute the planned commands, then emit
/// the JSON result.
fn execute_action(
    app: &App,
    action: Action,
    all: bool,
    packages: &[Package],
    plans: &[Plan],
    update_notice: Option<UpdateCacheNotice>,
    remove_deps: bool,
) -> Result<i32> {
    describe_selection(app, action, packages, all, update_notice, remove_deps);
    if app.opts.dry_run {
        return finish_dry_run(app, action, packages, all, plans);
    }
    if !confirm(app, action)? {
        return finish_declined(app, action, packages, all);
    }

    if plans.iter().any(Plan::needs_credentials) && sudo::required(&app.config) {
        sudo::ensure_authenticated(&app.out, &app.config, "run these package manager commands")?;
    }

    // Invalidate before and after: a refresh overlapping the action must not be
    // treated as current, and an interrupted transaction must not leave the
    // cache claiming to be current.
    let _action = match cache::ActionGuard::begin() {
        Ok(guard) => Some(guard),
        Err(err) => {
            app.out.warn(format!(
                "could not mark the cache action in progress: {err}; continuing, but concurrent refreshes may need a manual cache refresh"
            ));
            None
        }
    };
    mark_cache_stale(app);
    let result = execute_all(app, plans);
    mark_cache_stale(app);
    let (records, success, failure_message) = result?;

    if success {
        app.out
            .info(completion_message(action, all, packages.len()));
    } else if let Some(message) = &failure_message {
        app.out.error(message);
    }

    let exit_code = if success { 0 } else { 1 };
    let mut result = JsonResult::for_action(action, packages, all);
    result.accepted = true;
    result.success = success;
    result.commands = records;
    result.message = failure_message;
    result.exit_code = exit_code;
    app.out.print_json(&result)?;
    Ok(exit_code)
}
/// Print what the user selected and which operations it implies.
fn describe_selection(
    app: &App,
    action: Action,
    packages: &[Package],
    all: bool,
    update_notice: Option<UpdateCacheNotice>,
    remove_deps: bool,
) {
    if !all {
        let verb = match action {
            Action::Install => "installed",
            Action::Update => "updated",
            Action::Remove => "removed",
        };
        app.out.essential(format!(
            "The following {} will be {}:",
            count_label(packages.len(), "package", "packages"),
            verb
        ));
    } else if packages.is_empty() {
        app.out.essential(
            "Running a full upgrade so the package managers can refresh their metadata and apply anything new:",
        );
    } else {
        app.out.essential(format!(
            "Starting a full upgrade; the table shows the {} currently cached as upgradable:",
            count_label(packages.len(), "available update", "available updates")
        ));
    }
    if all && let Some(notice) = update_notice {
        if notice.unusable {
            app.out.warn(
                "The cached update list is unusable or incomplete; the full upgrade refreshes metadata itself.",
            );
        } else if notice.stale {
            app.out.warn(
                "The cached update list is stale because a package action changed the system since it was built; the full upgrade refreshes metadata itself.",
            );
        } else if notice.incomplete {
            app.out.warn(
                "The cached update list is incomplete because a backend failed or was not refreshed; the full upgrade refreshes metadata itself.",
            );
        } else if notice.metadata_stale {
            app.out.warn(
                "The cached update list may be out of date because a backend's metadata refresh was skipped or failed; the full upgrade refreshes metadata itself.",
            );
        }
    }
    if !packages.is_empty() {
        app.out.essential(picker::selection_table(packages));
        app.out.essential("");
    }
    if action == Action::Remove && remove_deps {
        app.out.essential(
            "Dependencies that are no longer needed will be removed as well where the package manager and its configuration enable it; apt and dnf may also remove other automatically installed packages that are already unneeded. Pass --no-autoremove to remove only the selected packages.",
        );
        app.out.essential("");
    }
}

fn finish_dry_run(
    app: &App,
    action: Action,
    packages: &[Package],
    all: bool,
    plans: &[Plan],
) -> Result<i32> {
    let mut commands = Vec::new();
    for plan in plans {
        let argv = sudo::final_argv(&app.config, plan);
        let rendered = render_argv(&argv);
        app.out
            .essential(format!("==> {}\n$ {}", plan.label, rendered));
        commands.push(
            JsonCommand::new(plan.backend.as_str(), &plan.label, rendered, true, None).planned(),
        );
    }
    if !app.opts.json {
        app.out.info("Dry run: no commands were executed.");
    }
    let mut result = JsonResult::for_action(action, packages, all);
    result.accepted = true;
    result.success = true;
    result.dry_run = true;
    result.commands = commands;
    result.message = Some("dry run: no commands were executed".into());
    app.out.print_json(&result)?;
    Ok(0)
}

fn finish_declined(app: &App, action: Action, packages: &[Package], all: bool) -> Result<i32> {
    let message = match action {
        Action::Install => "Installation declined. Nothing was installed.",
        Action::Update => "Update declined. Nothing was changed.",
        Action::Remove => "Removal declined. Nothing was removed.",
    };
    app.out.essential(message);
    let mut result = JsonResult::for_action(action, packages, all);
    // A completed decline is a successful no-op for automation; `accepted`
    // carries the fact that the user said no.
    result.success = true;
    result.message = Some(message.to_string());
    app.out.print_json(&result)?;
    Ok(0)
}

/// Run plans in order, stopping at the first failure.
fn execute_all(app: &App, plans: &[Plan]) -> Result<(Vec<JsonCommand>, bool, Option<String>)> {
    let mut records = Vec::new();
    for plan in plans {
        let record = match execute_plan(app, plan) {
            Ok(record) => record,
            Err(err) => {
                // The plan may have started (or an earlier plan already ran)
                // even though its output could not be collected. Keep the
                // completed records in the JSON result; ActionRunner already
                // invalidated before execution and will again afterwards.
                let rendered = render_argv(&sudo::final_argv(&app.config, plan));
                records.push(
                    JsonCommand::new(plan.backend.as_str(), &plan.label, rendered, false, None)
                        .with_output(String::new(), err.to_string()),
                );
                return Ok((
                    records,
                    false,
                    Some(format!("{} command failed: {err}", plan.backend.label())),
                ));
            }
        };
        let success = record.success;
        let exit = record.exit_code;
        records.push(record);
        if !success {
            let status = exit
                .map(|code| format!(" (exit code {code})"))
                .unwrap_or_default();
            return Ok((
                records,
                false,
                Some(format!("{} command failed{status}", plan.backend.label())),
            ));
        }
    }
    Ok((records, true, None))
}

/// Any attempted plan may have changed what the package managers report. Bump
/// the generation so every cached mode is treated as stale; the next picker
/// still opens instantly from it, then replaces its list with the fresh
/// snapshot, while non-interactive commands rebuild it up front.
fn mark_cache_stale(app: &App) {
    if let Err(err) = cache::bump_generation() {
        app.out.warn(format!(
            "could not mark the package cache stale; the next run may show old data: {err}"
        ));
    }
}

fn completion_message(action: Action, all: bool, package_count: usize) -> String {
    let packages = count_label(package_count, "package", "packages");
    match action {
        Action::Install => format!("Installation complete ({packages})."),
        Action::Update if all => "Full upgrade complete.".to_string(),
        Action::Update => format!("Update complete ({packages})."),
        Action::Remove => format!("Removal complete ({packages})."),
    }
}

fn confirm(app: &App, action: Action) -> Result<bool> {
    // Actions run straight through by default. `FZPM_CONFIRM` opts back
    // into the interactive prompt, which `--yes` can still skip.
    if !app.config.global.confirm || app.opts.yes {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        return Err(AppError::usage(format!(
            "refusing to {} without confirmation in a non-interactive session (stdin is not a terminal); pass --yes, or unset FZPM_CONFIRM (or set it to 0) to skip the prompt",
            action.verb()
        )));
    }
    let prompt = match action {
        Action::Install => "Proceed with installation? [y/N] ",
        Action::Update => "Proceed with update? [y/N] ",
        Action::Remove => "Proceed with removal? [y/N] ",
    };
    app.out.prompt(prompt);
    io::stdout().flush().ok();
    io::stderr().flush().ok();
    let mut line = String::new();
    let read = io::stdin().read_line(&mut line)?;
    if read == 0 {
        return Ok(false);
    }
    let answer = line.trim().to_ascii_lowercase();
    Ok(matches!(answer.as_str(), "y" | "yes"))
}

fn execute_plan(app: &App, plan: &Plan) -> Result<JsonCommand> {
    let argv = sudo::final_argv(&app.config, plan);
    let rendered = render_argv(&argv);
    app.out.info(format!("==> {}\n$ {}", plan.label, rendered));

    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]);
    for (key, value) in &plan.env {
        command.env(key, value);
    }
    if app.opts.json {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
    } else {
        command.stdout(Stdio::inherit()).stderr(Stdio::inherit());
    }
    command.stdin(Stdio::null());

    let output = command
        .output()
        .map_err(|e| AppError::new(format!("failed to start {}: {e}", argv[0])))?;

    let success = output.status.success();
    let exit_code = output.status.code();
    if app.opts.json {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stdout.is_empty() {
            eprint!("{stdout}");
        }
        if !stderr.is_empty() {
            eprint!("{stderr}");
        }
        return Ok(JsonCommand::new(
            plan.backend.as_str(),
            &plan.label,
            rendered,
            success,
            exit_code,
        )
        .with_output(cap(&stdout), cap(&stderr)));
    }
    Ok(JsonCommand::new(
        plan.backend.as_str(),
        &plan.label,
        rendered,
        success,
        exit_code,
    ))
}
