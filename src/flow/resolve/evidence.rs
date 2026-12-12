// SPDX-License-Identifier: GPL-2.0-only

//! Cache evidence: the visible/full index, ownership scans and refresh
//! readiness checks used while resolving explicit names.

use crate::backend::Action;
use crate::cache::{self, Mode};
use crate::error::{AppError, Result};
use crate::model::BackendId;

use super::matching::{entry_matches_name, entry_matches_presence};
use crate::flow::refresh::{refresh_and_cache, refresh_policy_for};
use crate::flow::{App, RefreshPolicy};

pub(super) fn ownership_evidence_invalid() -> Result<Vec<Mode>> {
    // Every mode is consulted as ownership evidence for some action; an
    // incoherent one could hide the real owner, so fail closed and name it.
    let mut invalid = Vec::new();
    for mode in Mode::all() {
        if cache::has_cache_data(mode) && !cache::is_coherent(mode)? {
            invalid.push(mode);
        }
    }
    Ok(invalid)
}

/// Cache rows used as evidence while resolving explicit package names.
///
/// `visible` is the current view's rows for handled backends. `full` also
/// carries installed and update rows, which are ownership evidence even when
/// the current view does not contain the name. `available` is only used to
/// prove that an available row also describes an installed package.
pub(super) struct EvidenceIndex {
    pub(super) visible: Vec<cache::IndexEntry>,
    pub(super) full: Vec<(Mode, cache::IndexEntry)>,
    pub(super) available: Vec<cache::IndexEntry>,
}

impl EvidenceIndex {
    pub(super) fn load(app: &App, mode: Mode) -> Result<Self> {
        // Keep the pre-refresh lookup as well: a refresh only queries the
        // enabled backends, so the fresh index may not contain evidence that an
        // explicit name belongs to a disabled backend. A stale row is still
        // better evidence than passing the name to a different manager.
        let mut full: Vec<(Mode, cache::IndexEntry)> = cache::load_index(mode)?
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
                cache::load_index(Mode::Installed)?
                    .into_iter()
                    .map(|entry| (Mode::Installed, entry)),
            );
        }
        let available = if mode != Mode::Available {
            // Available rows are ownership evidence only when they describe an
            // installed app; otherwise they merely say the package is available.
            cache::load_index(Mode::Available)?
        } else {
            Vec::new()
        };
        if mode != Mode::Updates {
            // Pending updates also prove the package is installed and carry its
            // Flatpak scope/ref.
            full.extend(
                cache::load_index(Mode::Updates)?
                    .into_iter()
                    .map(|entry| (Mode::Updates, entry)),
            );
        }
        Ok(Self {
            visible,
            full,
            available,
        })
    }
}

pub(super) struct OwnerScan {
    pub(super) allowed: Option<BackendId>,
    pub(super) disabled: Option<BackendId>,
    pub(super) unavailable: Option<BackendId>,
    pub(super) available_only: bool,
    pub(super) available_allowed: bool,
}

pub(super) fn scan_owners<'a>(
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
        let Some(pkg) = cache::lookup_in_mode(evidence_mode, &entry.key)? else {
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

pub(super) fn installed_evidence_ready(app: &App) -> Result<bool> {
    Ok(cache::load_current_index(Mode::Installed)?.is_some()
        && !app.manager.is_stale(Mode::Installed)?)
}

pub(super) fn installed_evidence_error(name: &str) -> AppError {
    AppError::usage(format!(
        "the installed cache is missing or stale and cannot determine whether '{name}' is installed; run `fzpm cache refresh --mode installed` first"
    ))
}

pub(super) fn prepare_evidence(app: &App, action: Action, mode: Mode) -> Result<()> {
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
        && cache::load_current_index(mode)?.is_none()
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
        && cache::load_current_index(mode)?.is_none()
    {
        app.out.warn(format!(
            "the {} cache is stale; --dry-run is showing a stale plan",
            mode.name()
        ));
    }
    Ok(())
}

pub(super) fn load_evidence(app: &App, mode: Mode) -> Result<(EvidenceIndex, bool)> {
    let mut evidence = EvidenceIndex::load(app, mode)?;
    let mut already_refreshed = false;
    if (evidence.visible.is_empty() || app.manager.is_stale(mode)?)
        && !app.opts.no_refresh
        && !app.opts.dry_run
    {
        let policy = refresh_policy_for(app, mode)?;
        refresh_and_cache(app, mode, policy)?;
        evidence = EvidenceIndex::load(app, mode)?;
        already_refreshed = true;
    }
    Ok((evidence, already_refreshed))
}
