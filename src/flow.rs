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
mod details;
mod refresh;
mod report;

pub use commands::{ListKind, cache_clear, cache_info, cache_path, cache_refresh, list, search};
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
        let resolved = resolve_names(app, action, mode, &names)?;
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
    run_action(app, action, packages, false, None)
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
        return run_action(app, action, packages, true, Some(notice));
    }

    if names.is_empty() {
        match pick_packages(app, action, mode)? {
            Some(packages) => {
                let all = packages.iter().any(|p| p.is_all_marker());
                if all {
                    // The cached rows are display-only here; the full upgrade
                    // asks the managers for fresh metadata.
                    let UpdateCacheState { packages, notice } = update_cache_state(app);
                    return run_action(app, action, packages, true, Some(notice));
                }
                run_action(app, action, packages, false, None)
            }
            None => Ok(130),
        }
    } else {
        let resolved = resolve_names(app, action, mode, &names)?;
        if resolved.is_empty() {
            return finish_without_action(
                app,
                action,
                &[],
                false,
                "No matching updates found. Nothing to do.",
            );
        }
        run_action(app, action, resolved, false, None)
    }
}

pub fn remove(app: &App, names: Vec<String>) -> Result<i32> {
    let action = Action::Remove;
    let mode = Mode::Installed;
    warn_unavailable_backends(app);
    let packages = if names.is_empty() {
        match pick_packages(app, action, mode)? {
            Some(packages) => packages,
            None => return Ok(130),
        }
    } else {
        let resolved = resolve_names(app, action, mode, &names)?;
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
    run_action(app, action, packages, false, None)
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
    let state = cache::snapshot_state(mode);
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
    !is_root() && app.config.no_sudo && !app.manager.root_refreshes(mode).is_empty()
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
    let _root_lock = cache::RootLock::acquire(false);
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
    let meta = snapshot.meta;
    // A generation mismatch always hides the rows, but a snapshot with no
    // rows in the selected view has nothing to hide, so it does not warn.
    let generation_stale =
        meta.generation != snapshot.generation || snapshot.generation != cache::generation();
    let cached = snapshot.packages;
    let stale = generation_stale && cached.iter().any(|pkg| app.manager.allows(&pkg.backend));
    let fresh: HashSet<&str> = meta
        .backends
        .iter()
        .filter(|stat| stat.is_fresh())
        .map(|stat| stat.backend.as_str())
        .collect();
    let incomplete = app.manager.ids().iter().any(|id| {
        meta.backends
            .iter()
            .find(|stat| stat.backend == id.as_str())
            .is_none_or(|stat| !stat.is_fresh())
    });
    let metadata_stale = app.manager.ids().iter().any(|id| {
        meta.backends
            .iter()
            .find(|stat| stat.backend == id.as_str())
            .is_some_and(crate::model::BackendStat::metadata_is_stale)
    });
    let packages = if generation_stale {
        Vec::new()
    } else {
        cached
            .into_iter()
            .filter(|pkg| app.manager.allows(&pkg.backend) && fresh.contains(pkg.backend.as_str()))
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

/// A package name the user asked for, optionally pinned to a backend
/// (`aur:foo`).
struct RequestedName {
    backend: Option<BackendId>,
    name: String,
}

fn ownership_evidence_invalid() -> Vec<Mode> {
    // Every mode is consulted as ownership evidence for some action; an
    // incoherent one could hide the real owner, so fail closed and name it.
    Mode::all()
        .into_iter()
        .filter(|mode| cache::has_cache_data(*mode) && !cache::is_coherent(*mode))
        .collect()
}

struct OwnerScan {
    allowed: Option<BackendId>,
    disabled: Option<BackendId>,
    unavailable: Option<BackendId>,
    available_only: bool,
    available_allowed: bool,
}

fn scan_owners<'a>(
    app: &App,
    entries: impl Iterator<Item = (&'a cache::IndexEntry, Mode, bool)>,
    name: &str,
) -> Result<OwnerScan> {
    let mut scan = OwnerScan {
        allowed: None,
        disabled: None,
        unavailable: None,
        available_only: false,
        available_allowed: false,
    };
    let entries: Vec<_> = entries.collect();
    let has_exact = entries
        .iter()
        .any(|(entry, _, _)| entry_matches_name(entry, name));
    for (entry, evidence_mode, require_installed) in entries {
        if !entry_matches_presence(entry, name) {
            continue;
        }
        // A qualified request is resolved by its exact row. Do not let a
        // base-name sibling mask a corrupt or missing exact record.
        if has_exact && !entry_matches_name(entry, name) {
            continue;
        }
        // Ownership evidence must come from a verified record. A same-size
        // edit can leave the index hash intact while the shard hash rejects
        // the record; fail closed instead of synthesizing a package for a
        // different manager.
        let Some(pkg) = cache::lookup_in_mode(evidence_mode, &entry.key) else {
            return Err(AppError::usage(format!(
                "the {} cache record for '{}' is missing or corrupt; run `fzpm cache refresh` first",
                evidence_mode.name(),
                entry.key
            )));
        };
        let Some(id) = entry
            .key
            .split_once(':')
            .and_then(|(prefix, _)| BackendId::parse(prefix))
        else {
            continue;
        };
        if require_installed && (!pkg.is_installed() || cache::generation_is_stale(evidence_mode)) {
            scan.available_only = true;
            if app.manager.allows(&id) {
                scan.available_allowed = true;
            } else if !app.manager.config.allows(&id) {
                scan.disabled.get_or_insert(id);
            } else if !app.manager.has(&id) {
                scan.unavailable.get_or_insert(id);
            }
            continue;
        }
        if app.manager.allows(&id) {
            scan.allowed = Some(id);
            break;
        }
        if !app.manager.config.allows(&id) {
            scan.disabled.get_or_insert(id);
        } else if !app.manager.has(&id) {
            scan.unavailable.get_or_insert(id);
        }
    }
    Ok(scan)
}

fn installed_evidence_ready(app: &App) -> bool {
    cache::load_current_index(Mode::Installed).is_some() && !app.manager.is_stale(Mode::Installed)
}

fn installed_evidence_error(name: &str) -> AppError {
    AppError::usage(format!(
        "the installed cache is missing or stale and cannot determine whether '{name}' is installed; run `fzpm cache refresh --mode installed` first"
    ))
}

fn resolve_names(app: &App, action: Action, mode: Mode, names: &[String]) -> Result<Vec<Package>> {
    let requested: Vec<RequestedName> = names
        .iter()
        .map(|name| {
            let pinned = name
                .split_once(':')
                .and_then(|(prefix, rest)| {
                    BackendId::parse_canonical(prefix).map(|backend| (backend, rest))
                })
                .filter(|(backend, _)| app.manager.has(backend));
            match pinned {
                Some((backend, rest)) => RequestedName {
                    backend: Some(backend),
                    name: rest.to_string(),
                },
                None => RequestedName {
                    backend: None,
                    name: name.clone(),
                },
            }
        })
        .collect();

    for request in &requested {
        if is_runtime_ref(&request.name) {
            return Err(AppError::usage(format!(
                "'{}' is a Flatpak runtime ref; fzpm cannot manage runtime refs because it lists applications only",
                request.name
            )));
        }
        if request.name.starts_with('-') {
            return Err(AppError::usage(format!(
                "'{}' looks like an option, not a package name",
                request.name
            )));
        }
    }

    for name in names {
        if let Some((prefix, _)) = name.split_once(':')
            && let Some(id) = BackendId::parse_canonical(prefix)
        {
            if !app.manager.config.allows(&id) {
                return Err(AppError::usage(format!(
                    "backend '{}' is disabled by --backend/FZPM_BACKENDS; remove the filter or include {}",
                    id.label(),
                    id.as_str()
                )));
            }
            if !app.manager.has(&id) {
                return Err(AppError::usage(format!(
                    "backend '{}' is enabled but not available on this system",
                    id.label()
                )));
            }
        }
    }

    // Installed/available evidence decides whether a name is installed, so it
    // must be current. Rebuild it when refresh is allowed instead of asserting
    // a stale snapshot is authoritative.
    if action != Action::Install
        && !app.opts.no_refresh
        && !app.opts.dry_run
        && (!cache::has_cache_data(Mode::Installed) || cache::generation_is_stale(Mode::Installed))
    {
        refresh_and_cache(app, Mode::Installed, RefreshPolicy::Automatic)?;
    }

    if action != Action::Install
        && app.opts.no_refresh
        && cache::has_cache_data(mode)
        && cache::load_current_index(mode).is_none()
    {
        return Err(AppError::usage(format!(
            "the {} cache is stale and --no-refresh/--dry-run cannot rebuild it; run `fzpm cache refresh --mode {}` first",
            mode.name(),
            mode.name()
        )));
    }
    if app.opts.dry_run
        && action != Action::Install
        && cache::has_cache_data(mode)
        && cache::load_current_index(mode).is_none()
    {
        app.out.warn(format!(
            "the {} cache is stale; --dry-run is showing a stale plan",
            mode.name()
        ));
    }

    // Keep the pre-refresh lookup as well: a refresh only queries the enabled
    // backends, so the fresh index may not contain evidence that an explicit
    // name belongs to a disabled backend. A stale row is still better evidence
    // than passing the name to a different manager; the refresh below replaces
    // the cache before any action runs.
    let mut full_index: Vec<(Mode, cache::IndexEntry)> = cache::load_index(mode)
        .into_iter()
        .map(|entry| (mode, entry))
        .collect();
    let mut index: Vec<cache::IndexEntry> = full_index
        .iter()
        .filter(|(_, entry)| app.manager.allows_key(&entry.key))
        .map(|(_, entry)| entry.clone())
        .collect();
    if mode != Mode::Installed {
        // Installed rows are ownership evidence even when the current view
        // (available or updates) does not contain the name.
        full_index.extend(
            cache::load_index(Mode::Installed)
                .into_iter()
                .map(|entry| (Mode::Installed, entry)),
        );
    }
    let mut available_evidence = if mode != Mode::Available {
        // Available rows are ownership evidence only when they describe an
        // installed app; otherwise they merely say the package is available.
        cache::load_index(Mode::Available)
    } else {
        Vec::new()
    };
    if mode != Mode::Updates {
        // Pending updates also prove the package is installed and carry its
        // Flatpak scope/ref.
        full_index.extend(
            cache::load_index(Mode::Updates)
                .into_iter()
                .map(|entry| (Mode::Updates, entry)),
        );
    }
    let mut already_refreshed = false;
    if (index.is_empty() || app.manager.is_stale(mode)) && !app.opts.no_refresh && !app.opts.dry_run
    {
        let policy = refresh_policy_for(app, mode);
        refresh_and_cache(app, mode, policy)?;
        index = visible_index(app, mode);
        full_index = cache::load_index(mode)
            .into_iter()
            .map(|entry| (mode, entry))
            .collect();
        if mode != Mode::Installed {
            full_index.extend(
                cache::load_index(Mode::Installed)
                    .into_iter()
                    .map(|entry| (Mode::Installed, entry)),
            );
        }
        if mode != Mode::Updates {
            full_index.extend(
                cache::load_index(Mode::Updates)
                    .into_iter()
                    .map(|entry| (Mode::Updates, entry)),
            );
        }
        available_evidence = if mode != Mode::Available {
            cache::load_index(Mode::Available)
        } else {
            Vec::new()
        };
        already_refreshed = true;
    }

    let mut resolved = Vec::new();
    let mut unresolved = Vec::new();
    for request in &requested {
        match best_match(mode, &index, &request.name, request.backend.clone())? {
            Some(pkg) => resolved.push(pkg),
            None => unresolved.push(RequestedName {
                backend: request.backend.clone(),
                name: request.name.clone(),
            }),
        }
    }

    // One retry after an automatic refresh catches packages that appeared
    // since the cache was built (for example a just-published AUR entry).
    if !unresolved.is_empty() && !app.opts.no_refresh && !app.opts.dry_run && !already_refreshed {
        refresh_and_cache(app, mode, RefreshPolicy::Automatic)?;
        let index = visible_index(app, mode);
        full_index = cache::load_index(mode)
            .into_iter()
            .map(|entry| (mode, entry))
            .collect();
        if mode != Mode::Installed {
            full_index.extend(
                cache::load_index(Mode::Installed)
                    .into_iter()
                    .map(|entry| (Mode::Installed, entry)),
            );
        }
        if mode != Mode::Updates {
            full_index.extend(
                cache::load_index(Mode::Updates)
                    .into_iter()
                    .map(|entry| (Mode::Updates, entry)),
            );
        }
        available_evidence = if mode != Mode::Available {
            cache::load_index(Mode::Available)
        } else {
            Vec::new()
        };
        let mut still_unresolved = Vec::new();
        for request in unresolved {
            match best_match(mode, &index, &request.name, request.backend.clone())? {
                Some(pkg) => resolved.push(pkg),
                None => still_unresolved.push(request),
            }
        }
        unresolved = still_unresolved;
    }

    for request in unresolved {
        if action != Action::Install
            && request.name.contains(':')
            && flatpak_ref_parts(&request.name).is_none()
        {
            if action == Action::Update {
                if let Some(index) = cache::load_current_index(Mode::Updates)
                    && let Some(mut pkg) = presence_lookup(
                        &index,
                        Mode::Updates,
                        &request.name,
                        request.backend.as_ref(),
                    )
                {
                    pkg.name = request.name.clone();
                    resolved.push(pkg);
                    continue;
                }
                let authoritative = cache::load_current_index(Mode::Updates).is_some()
                    && !app.manager.is_stale(Mode::Updates)
                    && !app.manager.metadata_is_stale(Mode::Updates);
                if authoritative {
                    continue;
                }
                return Err(AppError::usage(format!(
                    "refusing to update '{}': the update cache is stale; run `fzpm cache refresh --mode updates` first",
                    request.name
                )));
            } else if action == Action::Remove
                && let Some(index) = cache::load_current_index(Mode::Installed)
                && let Some(mut pkg) = presence_lookup(
                    &index,
                    Mode::Installed,
                    &request.name,
                    request.backend.as_ref(),
                )
            {
                pkg.name = request.name.clone();
                resolved.push(pkg);
                continue;
            }
        }
        // The lookup index is filtered to enabled backends. If the name still
        // exists in the pre-refresh index and has no allowed owner, it belongs
        // only to a disabled or unavailable backend: do not silently hand it
        // to a different manager as a pass-through. Use the index keys directly
        // because the refresh may already have overwritten the records that
        // `best_match` would look up.
        // A pinned request (`pacman:foo`) deliberately targets its backend and
        // must not be rejected because another backend also knows the name.
        let mut allowed_owner: Option<BackendId> = None;
        let mut available_only = false;
        let mut available_allowed = false;
        if request.backend.is_none() {
            // Installed/update evidence is authoritative; only fall back to
            // available rows when it contains no owner at all. This prevents an
            // available AUR row from overriding a disabled pacman owner.
            let primary = scan_owners(
                app,
                full_index.iter().map(|(mode, entry)| (entry, *mode, false)),
                &request.name,
            )?;
            let scan = if primary.allowed.is_none()
                && primary.disabled.is_none()
                && primary.unavailable.is_none()
            {
                scan_owners(
                    app,
                    available_evidence
                        .iter()
                        .map(|entry| (entry, Mode::Available, true)),
                    &request.name,
                )?
            } else {
                primary
            };
            allowed_owner = scan.allowed;
            available_only = scan.available_only;
            available_allowed = scan.available_allowed;
            if allowed_owner.is_none() && !(scan.available_only && scan.available_allowed) {
                if let Some(id) = scan.disabled {
                    return Err(AppError::usage(format!(
                        "'{}' is provided by the disabled {} backend; remove the filter or include {} in --backend/FZPM_BACKENDS",
                        request.name,
                        id.label(),
                        id.as_str()
                    )));
                }
                if let Some(id) = scan.unavailable {
                    return Err(AppError::usage(format!(
                        "'{}' belongs to the {} backend, which is enabled but not available on this system",
                        request.name,
                        id.label()
                    )));
                }
            }
        }
        if let Some(backend) = request.backend.as_ref() {
            // A pinned request still uses cached rows for version/source and
            // installed state. Verify every matching record before falling
            // through to a synthetic pass-through.
            for (evidence_mode, entry) in &full_index {
                if !entry_matches_presence(entry, &request.name) {
                    continue;
                }
                if entry
                    .key
                    .split_once(':')
                    .and_then(|(prefix, _)| BackendId::parse(prefix))
                    .as_ref()
                    != Some(backend)
                {
                    continue;
                }
                if cache::lookup_in_mode(*evidence_mode, &entry.key).is_none() {
                    return Err(AppError::usage(format!(
                        "the {} cache record for '{}' is missing or corrupt; run `fzpm cache refresh` first",
                        evidence_mode.name(),
                        entry.key
                    )));
                }
            }
            for entry in &available_evidence {
                if !entry_matches_presence(entry, &request.name) {
                    continue;
                }
                if entry
                    .key
                    .split_once(':')
                    .and_then(|(prefix, _)| BackendId::parse(prefix))
                    .as_ref()
                    != Some(backend)
                {
                    continue;
                }
                if cache::lookup_in_mode(Mode::Available, &entry.key).is_none() {
                    return Err(AppError::usage(format!(
                        "the available cache record for '{}' is missing or corrupt; run `fzpm cache refresh` first",
                        entry.key
                    )));
                }
            }
        }
        if action != Action::Install
            && let Some(backend) = request.backend.as_ref()
        {
            let mut available_match = false;
            let mut installed_evidence = false;
            for entry in &available_evidence {
                if !entry_matches_presence(entry, &request.name) {
                    continue;
                }
                let Some(id) = entry
                    .key
                    .split_once(':')
                    .and_then(|(prefix, _)| BackendId::parse(prefix))
                else {
                    continue;
                };
                if &id != backend {
                    continue;
                }
                let Some(pkg) = cache::lookup_in_mode(Mode::Available, &entry.key) else {
                    return Err(AppError::usage(format!(
                        "the available cache record for '{}' is missing or corrupt; run `fzpm cache refresh` first",
                        entry.key
                    )));
                };
                available_match = true;
                if pkg.is_installed() && !cache::generation_is_stale(Mode::Available) {
                    installed_evidence = true;
                }
            }
            if available_match {
                for (mode, entry) in &full_index {
                    if *mode == Mode::Available || !entry_matches_presence(entry, &request.name) {
                        continue;
                    }
                    let Some(id) = entry
                        .key
                        .split_once(':')
                        .and_then(|(prefix, _)| BackendId::parse(prefix))
                    else {
                        continue;
                    };
                    if &id != backend {
                        continue;
                    }
                    let Some(pkg) = cache::lookup_in_mode(*mode, &entry.key) else {
                        return Err(AppError::usage(format!(
                            "the {} cache record for '{}' is missing or corrupt; run `fzpm cache refresh` first",
                            mode.name(),
                            entry.key
                        )));
                    };
                    if pkg.is_installed() && !cache::generation_is_stale(*mode) {
                        installed_evidence = true;
                    }
                }
            }
            if available_match && !installed_evidence {
                if !installed_evidence_ready(app) {
                    return Err(installed_evidence_error(&request.name));
                }
                let operation = if action == Action::Update {
                    "update"
                } else {
                    "remove"
                };
                return Err(AppError::usage(format!(
                    "'{}' is available but not installed; nothing to {operation}",
                    request.name
                )));
            }
        }
        if action == Action::Update {
            let installed_index: Vec<cache::IndexEntry> =
                cache::load_current_index(Mode::Installed)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|entry| app.manager.allows_key(&entry.key))
                    .collect();
            if let Some(pkg) = best_match(
                Mode::Installed,
                &installed_index,
                &request.name,
                request.backend.clone(),
            )? {
                // Flatpak needs the installed row for its scope/ref. For other
                // managers there is no cached update, so do not present an
                // installed version as an update target.
                if pkg.backend == BackendId::Flatpak {
                    let authoritative = cache::load_current_index(Mode::Updates).is_some()
                        && !app.manager.is_stale(Mode::Updates)
                        && !app.manager.metadata_is_stale(Mode::Updates);
                    if !authoritative {
                        resolved.push(pkg);
                    }
                } else if cache::load_current_index(Mode::Updates).is_none()
                    || app.manager.is_stale(Mode::Updates)
                    || app.manager.metadata_is_stale(Mode::Updates)
                {
                    return Err(AppError::usage(format!(
                        "refusing to update '{}': the update cache is stale; run `fzpm cache refresh --mode updates` first",
                        request.name
                    )));
                }
                // A current empty update cache means the package is already up
                // to date; leave it out of the plan.
                continue;
            }
        }
        let invalid_modes = ownership_evidence_invalid();
        if allowed_owner.is_none() && request.backend.is_none() && !invalid_modes.is_empty() {
            let names = invalid_modes
                .iter()
                .map(Mode::name)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(AppError::usage(format!(
                "the {} cache is incomplete and cannot identify the owner of '{}'; run `fzpm cache refresh` first",
                names, request.name
            )));
        }
        if allowed_owner.is_none()
            && available_only
            && available_allowed
            && action != Action::Install
        {
            if !installed_evidence_ready(app) {
                return Err(installed_evidence_error(&request.name));
            }
            let operation = if action == Action::Update {
                "update"
            } else {
                "remove"
            };
            return Err(AppError::usage(format!(
                "'{}' is available but not installed; nothing to {operation}",
                request.name
            )));
        }
        if action != Action::Install
            && !installed_evidence_ready(app)
            && flatpak_ref_parts(&request.name).is_none()
        {
            return Err(installed_evidence_error(&request.name));
        }
        if action != Action::Install
            && request.backend.is_none()
            && installed_evidence_ready(app)
            && flatpak_ref_parts(&request.name).is_none()
        {
            let installed_has = cache::load_current_index(Mode::Installed).is_some_and(|index| {
                index
                    .iter()
                    .any(|entry| entry_matches_presence(entry, &request.name))
            });
            let updates_has = action == Action::Update
                && cache::load_current_index(Mode::Updates).is_some_and(|index| {
                    index
                        .iter()
                        .any(|entry| entry_matches_presence(entry, &request.name))
                });
            if !installed_has && !updates_has {
                let operation = if action == Action::Update {
                    "update"
                } else {
                    "remove"
                };
                return Err(AppError::usage(format!(
                    "'{}' is not installed; nothing to {operation}",
                    request.name
                )));
            }
        }
        if request.backend.is_none() && flatpak_ref_parts(&request.name).is_some() {
            if !app.manager.config.allows(&BackendId::Flatpak) {
                return Err(AppError::usage(format!(
                    "'{}' is a Flatpak ref, but the flatpak backend is disabled by --backend/FZPM_BACKENDS; remove the filter or include flatpak",
                    request.name
                )));
            }
            if !app.manager.has(&BackendId::Flatpak) {
                return Err(AppError::usage(format!(
                    "'{}' is a Flatpak ref, but the flatpak backend is enabled and not available on this system",
                    request.name
                )));
            }
            return Err(flatpak_ref_error(action, &request.name, mode));
        }
        let explicit_aur = matches!(request.backend, Some(BackendId::Aur));
        let backend = match request.backend {
            Some(id) => id,
            None => match allowed_owner {
                Some(id) => id,
                None => app.manager.primary_backend(&request.name).ok_or_else(|| {
                    AppError::new(format!("no backend available to handle '{}'", request.name))
                })?,
            },
        };
        if backend == BackendId::Flatpak && flatpak_ref_parts(&request.name).is_some() {
            return Err(flatpak_ref_error(action, &request.name, mode));
        }
        if backend == BackendId::Flatpak && action != Action::Install {
            return Err(AppError::usage(format!(
                "flatpak package '{}' is not in the {} cache; refresh the cache or select it in the picker so the installation scope is known",
                request.name,
                mode.name()
            )));
        }
        app.out.warn(format!(
            "'{}' is not in the {} cache; passing it directly to {}",
            request.name,
            mode.name(),
            backend
        ));
        let mut pkg = crate::backend::synthetic_package(backend, &request.name, action);
        if explicit_aur {
            // An explicit `aur:name` must force makepkg even when the AUR
            // entry is shadowed by a repository package.
            pkg.repo = "aur".to_string();
            pkg.key = format!("aur:aur::{}", request.name);
        }
        resolved.push(pkg);
    }

    resolved.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.key.cmp(&b.key)));
    resolved.dedup_by(|a, b| a.key == b.key);
    Ok(resolved)
}

/// The package name embedded in a cache key.
///
/// Most keys are `backend:repo:scope:name`, but Flatpak installed/update keys
/// carry the branch and architecture after the app ID:
/// `flatpak:origin:installation:application:branch:arch`.
fn key_matches_name(key: &str, name: &str) -> bool {
    if key.starts_with("flatpak:") {
        let fields: Vec<&str> = key.split(':').collect();
        if fields.len() >= 6 {
            let application = fields[fields.len() - 3];
            let branch = fields[fields.len() - 2];
            let arch = fields[fields.len() - 1];
            if let Some((wanted_application, wanted_arch, wanted_branch)) = flatpak_ref_parts(name)
            {
                // Installed/update keys end in application:branch:arch. Reading
                // from the right keeps a colon in the installation id harmless.
                return application == wanted_application
                    && branch == wanted_branch
                    && arch == wanted_arch;
            }
            return application == name;
        }
        // Available keys are flatpak:::application.
        return fields.get(3) == Some(&name);
    }
    // The name is the fourth field; apt names may themselves contain a colon
    // (`foo:amd64`), so keep the remainder intact.
    key.splitn(4, ':').nth(3) == Some(name)
}

fn entry_matches_name(entry: &cache::IndexEntry, name: &str) -> bool {
    if entry.key.starts_with("flatpak:") {
        key_matches_name(&entry.key, name)
    } else {
        entry.name == name
    }
}

/// Presence matching is looser than resolution: an apt arch-qualified
/// request may correspond to a cached base name. It must never be used to
/// choose the package that is actually planned.
fn entry_matches_presence(entry: &cache::IndexEntry, name: &str) -> bool {
    entry_matches_name(entry, name)
        || (!entry.key.starts_with("flatpak:")
            && name
                .rsplit_once(':')
                .is_some_and(|(base, _)| entry.name == base))
}

fn presence_lookup(
    index: &[cache::IndexEntry],
    mode: Mode,
    name: &str,
    backend: Option<&BackendId>,
) -> Option<Package> {
    for entry in index {
        if entry_matches_name(entry, name) || !entry_matches_presence(entry, name) {
            continue;
        }
        let Some(id) = entry
            .key
            .split_once(':')
            .and_then(|(prefix, _)| BackendId::parse(prefix))
        else {
            continue;
        };
        if backend.is_some_and(|backend| &id != backend) {
            continue;
        }
        if let Some(pkg) = cache::lookup_in_mode(mode, &entry.key) {
            return Some(pkg);
        }
    }
    None
}

fn is_runtime_ref(name: &str) -> bool {
    let parts: Vec<&str> = name.split('/').collect();
    parts.len() == 4 && parts[0] == "runtime"
}

fn flatpak_ref_parts(name: &str) -> Option<(&str, &str, &str)> {
    let parts: Vec<&str> = name.split('/').collect();
    let (application, arch, branch) = match parts.as_slice() {
        [application, arch, branch] => (*application, *arch, *branch),
        [kind, application, arch, branch] if *kind == "app" || *kind == "runtime" => {
            (*application, *arch, *branch)
        }
        _ => return None,
    };
    if application.is_empty() || arch.is_empty() || branch.is_empty() {
        return None;
    }
    Some((application, arch, branch))
}

fn flatpak_ref_error(action: Action, name: &str, mode: Mode) -> AppError {
    if action == Action::Install {
        AppError::usage(format!(
            "fzpm resolves flatpak installs from a bare app ID; it cannot infer the installation scope for the full ref '{name}'. Install the app, then use the full ref for update/remove"
        ))
    } else {
        AppError::usage(format!(
            "flatpak ref '{name}' is not in the {} cache; refresh the cache or select it in the picker so the installation scope is known",
            mode.name()
        ))
    }
}

fn best_match(
    mode: Mode,
    index: &[cache::IndexEntry],
    name: &str,
    backend_filter: Option<BackendId>,
) -> Result<Option<Package>> {
    let matching: Vec<&cache::IndexEntry> = index
        .iter()
        .filter(|entry| entry_matches_name(entry, name))
        .collect();
    let flatpak_keys: Vec<&str> = matching
        .iter()
        .filter(|entry| entry.key.starts_with("flatpak:"))
        .map(|entry| entry.key.as_str())
        .collect();
    let flatpak_view = backend_filter
        .as_ref()
        .is_none_or(|backend| backend == &BackendId::Flatpak);
    if matching.len() > 1 && flatpak_keys.len() == matching.len() && flatpak_view {
        let refs = flatpak_keys.join(", ");
        return Err(AppError::usage(if flatpak_keys_share_ref(&flatpak_keys) {
            format!(
                "'{name}' matches multiple cached flatpak installations ({refs}); remove the duplicate installation or select it in the picker"
            )
        } else {
            format!(
                "'{name}' matches multiple cached flatpak refs ({refs}); use a full app/arch/branch ref"
            )
        }));
    }
    let mut candidates: Vec<Package> = Vec::new();
    for entry in matching {
        let Some(pkg) = cache::lookup_in_mode(mode, &entry.key) else {
            // The per-shard hash rejected this record. Ambiguous Flatpak keys
            // were already rejected above; for everything else fall back to the
            // requested name instead of trusting a corrupt row.
            continue;
        };
        if let Some(filter) = &backend_filter
            && &pkg.backend != filter
        {
            continue;
        }
        candidates.push(pkg);
    }
    if candidates.len() > 1
        && candidates
            .iter()
            .all(|pkg| pkg.backend == BackendId::Flatpak)
    {
        let refs = candidates
            .iter()
            .map(|pkg| pkg.key.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(AppError::usage(if flatpak_ref_parts(name).is_some() {
            format!(
                "'{name}' matches multiple cached flatpak installations ({refs}); remove the duplicate installation or select it in the picker"
            )
        } else {
            format!(
                "'{name}' matches multiple cached flatpak refs ({refs}); use a full app/arch/branch ref"
            )
        }));
    }
    // Only the backend is a decision here (a native manager before an AUR
    // helper); the package manager resolves repository/version at install time.
    candidates.sort_by(|a, b| {
        a.backend
            .priority()
            .cmp(&b.backend.priority())
            .then_with(|| a.repo.cmp(&b.repo))
    });
    Ok(candidates.into_iter().next())
}

fn flatpak_keys_share_ref(keys: &[&str]) -> bool {
    let mut fields = keys.iter().map(|key| key.split(':').collect::<Vec<_>>());
    let Some(first) = fields.next() else {
        return false;
    };
    if first.len() < 6 {
        return false;
    }
    let reference = &first[first.len() - 3..];
    fields.all(|fields| fields.len() >= 6 && fields[fields.len() - 3..] == *reference)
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

fn run_action(
    app: &App,
    action: Action,
    mut packages: Vec<Package>,
    all: bool,
    update_notice: Option<UpdateCacheNotice>,
) -> Result<i32> {
    if packages.is_empty() && !all {
        // The update picker reports an empty view through this path; keep the
        // message specific instead of adding a second "Nothing to do." line.
        let message = match action {
            Action::Update if app.manager.has(&BackendId::Flatpak) => {
                "No application updates available. Run `fzpm update --all` to apply Flatpak runtime updates."
            }
            Action::Update => "No updates available.",
            _ => "Nothing to do.",
        };
        return finish_without_action(app, action, &packages, all, message);
    }
    // Update rows already carry the manager's old/new versions and source.
    // Re-querying `pacman -Si` for every one was the main reason an update
    // with many packages crawled before the confirmation table. Installs
    // still resolve names in one batched call per backend.
    if action == Action::Install {
        details::resolve(app, &mut packages);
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
    let plans = app.manager.plans(action, &packages, all)?;

    if plans.is_empty() {
        let message = if action == Action::Update && all {
            "No upgrade commands are needed for the enabled backends."
        } else {
            "No commands to run. Nothing to do."
        };
        return finish_without_action(app, action, &packages, all, message);
    }
    describe_selection(app, action, &packages, all, update_notice);
    if app.opts.dry_run {
        return finish_dry_run(app, action, &packages, all, &plans);
    }
    if !confirm(app, action)? {
        return finish_declined(app, action, &packages, all);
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
    let result = execute_all(app, &plans);
    mark_cache_stale(app);
    let (records, success, failure_message) = result?;

    if success {
        app.out
            .info(completion_message(action, all, packages.len()));
    } else if let Some(message) = &failure_message {
        app.out.error(message);
    }

    let exit_code = if success { 0 } else { 1 };
    let mut result = JsonResult::for_action(action, &packages, all);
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
                // completed records in the JSON result; run_action already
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
    if app.opts.yes {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        return Err(AppError::usage(format!(
            "refusing to {} without confirmation in a non-interactive session (stdin is not a terminal); pass --yes to automate",
            action.verb()
        )));
    }
    let prompt = match action {
        Action::Install => "Proceed with installation? [y/N] ",
        Action::Update => "Proceed with update? [y/N] ",
        Action::Remove => "Proceed with removal? [y/N] ",
    };
    if app.opts.json {
        eprint!("{prompt}");
    } else {
        print!("{prompt}");
    }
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

#[cfg(test)]
mod tests {
    use super::key_matches_name;

    #[test]
    fn apt_arch_qualified_names_match_the_fourth_key_field() {
        assert!(key_matches_name("apt:stable::foo:amd64", "foo:amd64"));
        assert!(!key_matches_name("apt:stable::foo:amd64", "amd64"));
        assert!(key_matches_name("pacman:extra::foo", "foo"));
        assert!(key_matches_name(
            "flatpak:flathub:user:org.example.App:stable:x86_64",
            "org.example.App"
        ));
    }
}
