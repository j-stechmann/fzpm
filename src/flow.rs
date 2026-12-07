// SPDX-License-Identifier: GPL-2.0-only

use crate::backend::{Action, Config, Manager};
use crate::cache::{self, Mode};
use crate::error::{AppError, Result};
use crate::model::Package;
use crate::output::Out;
use crate::picker::{self, PickerOptions};
use crate::util::{is_root, truncate};
use std::collections::HashSet;

mod action;
mod commands;
mod refresh;
mod report;
mod resolve;

use action::{ActionRunner, RemovalMode, finish_without_action};
pub use commands::{cache_clear, cache_info, cache_path, cache_refresh, list, search};
use refresh::{no_backend_error, no_cache_error, refresh_and_cache, refresh_policy_for};
use report::JsonResult;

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
