// SPDX-License-Identifier: GPL-2.0-only

//! Explicit package-name resolution: pinned names, cache evidence, backend
//! ownership, install-state checks and Flatpak refs.

use crate::backend::Action;
use crate::cache::{self, Mode};
use crate::error::{AppError, Result};
use crate::model::{BackendId, Package};

use super::refresh::{refresh_and_cache, refresh_policy_for};
use super::{App, RefreshPolicy};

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

/// Cache rows used as evidence while resolving explicit package names.
///
/// `visible` is the current view's rows for handled backends. `full` also
/// carries installed and update rows, which are ownership evidence even when
/// the current view does not contain the name. `available` is only used to
/// prove that an available row also describes an installed package.
struct EvidenceIndex {
    visible: Vec<cache::IndexEntry>,
    full: Vec<(Mode, cache::IndexEntry)>,
    available: Vec<cache::IndexEntry>,
}

impl EvidenceIndex {
    fn load(app: &App, mode: Mode) -> Self {
        // Keep the pre-refresh lookup as well: a refresh only queries the
        // enabled backends, so the fresh index may not contain evidence that an
        // explicit name belongs to a disabled backend. A stale row is still
        // better evidence than passing the name to a different manager.
        let mut full: Vec<(Mode, cache::IndexEntry)> = cache::load_index(mode)
            .into_iter()
            .map(|entry| (mode, entry))
            .collect();
        let visible: Vec<cache::IndexEntry> = full
            .iter()
            .filter(|(_, entry)| app.manager.allows_key(&entry.key))
            .map(|(_, entry)| entry.clone())
            .collect();
        if mode != Mode::Installed {
            // Installed rows are ownership evidence even when the current view
            // (available or updates) does not contain the name.
            full.extend(
                cache::load_index(Mode::Installed)
                    .into_iter()
                    .map(|entry| (Mode::Installed, entry)),
            );
        }
        let available = if mode != Mode::Available {
            // Available rows are ownership evidence only when they describe an
            // installed app; otherwise they merely say the package is available.
            cache::load_index(Mode::Available)
        } else {
            Vec::new()
        };
        if mode != Mode::Updates {
            // Pending updates also prove the package is installed and carry its
            // Flatpak scope/ref.
            full.extend(
                cache::load_index(Mode::Updates)
                    .into_iter()
                    .map(|entry| (Mode::Updates, entry)),
            );
        }
        Self {
            visible,
            full,
            available,
        }
    }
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
        let Some(id) = crate::key::backend(&entry.key) else {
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

fn parse_requested(app: &App, names: &[String]) -> Vec<RequestedName> {
    names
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
        .collect()
}

fn validate_requested(app: &App, requested: &[RequestedName], names: &[String]) -> Result<()> {
    for request in requested {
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
    Ok(())
}

/// Make the installed/available evidence current enough to decide installed
/// state, and report when --no-refresh/--dry-run must use a stale plan.
fn prepare_evidence(app: &App, action: Action, mode: Mode) -> Result<()> {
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
    Ok(())
}

fn load_evidence(app: &App, mode: Mode) -> Result<(EvidenceIndex, bool)> {
    let mut evidence = EvidenceIndex::load(app, mode);
    let mut already_refreshed = false;
    if (evidence.visible.is_empty() || app.manager.is_stale(mode))
        && !app.opts.no_refresh
        && !app.opts.dry_run
    {
        let policy = refresh_policy_for(app, mode);
        refresh_and_cache(app, mode, policy)?;
        evidence = EvidenceIndex::load(app, mode);
        already_refreshed = true;
    }
    Ok((evidence, already_refreshed))
}

fn collect_matches(
    mode: Mode,
    requested: &[RequestedName],
    evidence: &EvidenceIndex,
) -> Result<(Vec<Package>, Vec<RequestedName>)> {
    let mut resolved = Vec::new();
    let mut unresolved = Vec::new();
    for request in requested {
        match best_match(
            mode,
            &evidence.visible,
            &request.name,
            request.backend.clone(),
        )? {
            Some(pkg) => resolved.push(pkg),
            None => unresolved.push(RequestedName {
                backend: request.backend.clone(),
                name: request.name.clone(),
            }),
        }
    }
    Ok((resolved, unresolved))
}

pub(super) fn resolve_names(
    app: &App,
    action: Action,
    mode: Mode,
    names: &[String],
) -> Result<Vec<Package>> {
    let requested = parse_requested(app, names);
    validate_requested(app, &requested, names)?;
    prepare_evidence(app, action, mode)?;
    let (mut evidence, already_refreshed) = load_evidence(app, mode)?;
    let (mut resolved, mut unresolved) = collect_matches(mode, &requested, &evidence)?;

    // One retry after an automatic refresh catches packages that appeared
    // since the cache was built (for example a just-published AUR entry).
    if !unresolved.is_empty() && !app.opts.no_refresh && !app.opts.dry_run && !already_refreshed {
        refresh_and_cache(app, mode, RefreshPolicy::Automatic)?;
        evidence = EvidenceIndex::load(app, mode);
        let (newly_resolved, still_unresolved) = collect_matches(mode, &unresolved, &evidence)?;
        resolved.extend(newly_resolved);
        unresolved = still_unresolved;
    }

    for request in unresolved {
        if let Some(pkg) = resolve_unresolved(app, action, mode, &request, &evidence)? {
            resolved.push(pkg);
        }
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
    if crate::key::is_flatpak(key)
        && let Some((wanted_application, wanted_arch, wanted_branch)) = flatpak_ref_parts(name)
    {
        // Installed/update keys end in application:branch:arch. Reading from
        // the right keeps a colon in the installation id harmless.
        return crate::key::flatpak_parts(key).is_some_and(|(application, branch, arch)| {
            application == wanted_application && branch == wanted_branch && arch == wanted_arch
        });
    }
    // The name is the fourth field; apt names may themselves contain a colon
    // (`foo:amd64`), so keep the remainder intact.
    crate::key::package_name(key) == Some(name)
}

fn entry_matches_name(entry: &cache::IndexEntry, name: &str) -> bool {
    if crate::key::is_flatpak(&entry.key) {
        key_matches_name(&entry.key, name)
    } else {
        entry.name == name
    }
}

/// Presence matching is looser than resolution: an apt arch-qualified request
/// may correspond to a cached base name. It must never be used to choose the
/// package that is actually planned, and it only applies to apt, whose
/// `name:arch` syntax is the one package-name qualifier fzpm supports.
fn entry_matches_presence(entry: &cache::IndexEntry, name: &str) -> bool {
    entry_matches_name(entry, name)
        || (crate::key::backend(&entry.key) == Some(BackendId::Apt)
            && name
                .rsplit_once(':')
                .is_some_and(|(base, _)| entry.name == base))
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
        .filter(|entry| crate::key::is_flatpak(&entry.key))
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
    let Some(first) = keys.first().and_then(|key| crate::key::flatpak_parts(key)) else {
        return false;
    };
    keys.iter()
        .all(|key| crate::key::flatpak_parts(key) == Some(first))
}

struct OwnerResolution {
    allowed: Option<BackendId>,
    available_only: bool,
    available_allowed: bool,
}

/// Find the backend that owns an unpinned name, rejecting a name that belongs
/// only to a disabled or unavailable backend. Pinned requests skip the scan.
fn resolve_owner(
    app: &App,
    request: &RequestedName,
    evidence: &EvidenceIndex,
) -> Result<OwnerResolution> {
    let mut resolution = OwnerResolution {
        allowed: None,
        available_only: false,
        available_allowed: false,
    };
    if request.backend.is_some() {
        return Ok(resolution);
    }

    // Installed/update evidence is authoritative; only fall back to available
    // rows when it contains no owner at all. This prevents an available AUR
    // row from overriding a disabled pacman owner.
    let primary = scan_owners(
        app,
        evidence
            .full
            .iter()
            .map(|(mode, entry)| (entry, *mode, false)),
        &request.name,
    )?;
    let scan =
        if primary.allowed.is_none() && primary.disabled.is_none() && primary.unavailable.is_none()
        {
            scan_owners(
                app,
                evidence
                    .available
                    .iter()
                    .map(|entry| (entry, Mode::Available, true)),
                &request.name,
            )?
        } else {
            primary
        };
    resolution.allowed = scan.allowed;
    resolution.available_only = scan.available_only;
    resolution.available_allowed = scan.available_allowed;
    if resolution.allowed.is_none() && !(scan.available_only && scan.available_allowed) {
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
    Ok(resolution)
}

/// Verify every cached row that a pinned request may use as evidence.
fn verify_pinned_records(request: &RequestedName, evidence: &EvidenceIndex) -> Result<()> {
    let Some(backend) = request.backend.as_ref() else {
        return Ok(());
    };
    // A pinned request still uses cached rows for version/source and installed
    // state. Verify every matching record before falling through to a
    // synthetic pass-through.
    for (evidence_mode, entry) in &evidence.full {
        if !entry_matches_presence(entry, &request.name) {
            continue;
        }
        if crate::key::backend(&entry.key).as_ref() != Some(backend) {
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
    for entry in &evidence.available {
        if !entry_matches_presence(entry, &request.name) {
            continue;
        }
        if crate::key::backend(&entry.key).as_ref() != Some(backend) {
            continue;
        }
        if cache::lookup_in_mode(Mode::Available, &entry.key).is_none() {
            return Err(AppError::usage(format!(
                "the available cache record for '{}' is missing or corrupt; run `fzpm cache refresh` first",
                entry.key
            )));
        }
    }
    Ok(())
}

/// Reject a pinned update/remove whose only evidence is an available row.
fn check_pinned_install_evidence(
    app: &App,
    action: Action,
    request: &RequestedName,
    evidence: &EvidenceIndex,
) -> Result<()> {
    if action == Action::Install {
        return Ok(());
    }
    let Some(backend) = request.backend.as_ref() else {
        return Ok(());
    };
    let mut available_match = false;
    let mut installed_evidence = false;
    for entry in &evidence.available {
        if !entry_matches_presence(entry, &request.name) {
            continue;
        }
        let Some(id) = crate::key::backend(&entry.key) else {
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
        for (mode, entry) in &evidence.full {
            if *mode == Mode::Available || !entry_matches_presence(entry, &request.name) {
                continue;
            }
            let Some(id) = crate::key::backend(&entry.key) else {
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
    Ok(())
}

enum UpdateResolution {
    /// No installed row matched; continue with the normal ownership checks.
    Continue,
    /// Use this installed row for an update (Flatpak needs its scope/ref).
    Resolved(Box<Package>),
    /// The package is already current; do not plan anything.
    NoOp,
}

fn update_resolution(app: &App, request: &RequestedName) -> Result<UpdateResolution> {
    let installed_index: Vec<cache::IndexEntry> = cache::load_current_index(Mode::Installed)
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| app.manager.allows_key(&entry.key))
        .collect();
    let Some(pkg) = best_match(
        Mode::Installed,
        &installed_index,
        &request.name,
        request.backend.clone(),
    )?
    else {
        return Ok(UpdateResolution::Continue);
    };
    if pkg.backend == BackendId::Flatpak {
        // Flatpak needs the installed row for its scope/ref. For other
        // managers there is no cached update, so do not present an installed
        // version as an update target.
        let authoritative = cache::load_current_index(Mode::Updates).is_some()
            && !app.manager.is_stale(Mode::Updates)
            && !app.manager.metadata_is_stale(Mode::Updates);
        if !authoritative {
            return Ok(UpdateResolution::Resolved(Box::new(pkg)));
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
    // A current empty update cache means the package is already up to date.
    Ok(UpdateResolution::NoOp)
}

/// Build the synthetic package used when a valid name is not in the cache.
fn pass_through_package(
    app: &App,
    action: Action,
    mode: Mode,
    request: &RequestedName,
    allowed_owner: Option<BackendId>,
) -> Result<Package> {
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
    let explicit_aur = matches!(&request.backend, Some(BackendId::Aur));
    let backend = match &request.backend {
        Some(id) => id.clone(),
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
        // An explicit `aur:name` must force makepkg even when the AUR entry is
        // shadowed by a repository package.
        pkg.repo = "aur".to_string();
        pkg.key = crate::key::make(&BackendId::Aur, "aur", "", &request.name);
    }
    Ok(pkg)
}

/// Resolve one explicit name that was not found in the visible index.
///
/// Returns `None` when the request is a no-op (for example an update that
/// is already current).
fn resolve_unresolved(
    app: &App,
    action: Action,
    mode: Mode,
    request: &RequestedName,
    evidence: &EvidenceIndex,
) -> Result<Option<Package>> {
    // Presence matching is deliberately looser than resolution: an apt
    // arch-qualified request can be recognized by its cached base row, but
    // that row must never be used as the plan. Pinned requests deliberately
    // target their backend and must not be rejected because another backend
    // also knows the name.
    let owner = resolve_owner(app, request, evidence)?;
    verify_pinned_records(request, evidence)?;
    check_pinned_install_evidence(app, action, request, evidence)?;

    if action == Action::Update {
        match update_resolution(app, request)? {
            UpdateResolution::Continue => {}
            UpdateResolution::Resolved(pkg) => return Ok(Some(*pkg)),
            UpdateResolution::NoOp => return Ok(None),
        }
    }

    let invalid_modes = ownership_evidence_invalid();
    if owner.allowed.is_none() && request.backend.is_none() && !invalid_modes.is_empty() {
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
    if owner.allowed.is_none()
        && owner.available_only
        && owner.available_allowed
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
    Ok(Some(pass_through_package(
        app,
        action,
        mode,
        request,
        owner.allowed,
    )?))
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
