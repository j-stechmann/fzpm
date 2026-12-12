// SPDX-License-Identifier: GPL-2.0-only

//! Backend ownership, pinned-record verification, installed-state checks and
//! update resolution for names missing from the visible index.

use crate::backend::Action;
use crate::cache::{self, Mode};
use crate::error::{AppError, Result};
use crate::model::{BackendId, Package};

use super::evidence::{
    EvidenceIndex, installed_evidence_error, installed_evidence_ready, scan_owners,
};
use super::matching::{best_match, entry_matches_presence};
use super::request::RequestedName;
use crate::flow::App;

pub(super) struct OwnerResolution {
    pub(super) allowed: Option<BackendId>,
    pub(super) available_only: bool,
    pub(super) available_allowed: bool,
}

/// Find the backend that owns an unpinned name, rejecting a name that belongs
/// only to a disabled or unavailable backend. Pinned requests skip the scan.
pub(super) fn resolve_owner(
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
pub(super) fn verify_pinned_records(
    request: &RequestedName,
    evidence: &EvidenceIndex,
) -> Result<()> {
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
        if cache::lookup_in_mode(*evidence_mode, &entry.key)?.is_none() {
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
        if cache::lookup_in_mode(Mode::Available, &entry.key)?.is_none() {
            return Err(AppError::usage(format!(
                "the available cache record for '{}' is missing or corrupt; run `fzpm cache refresh` first",
                entry.key
            )));
        }
    }
    Ok(())
}

/// Reject a pinned update/remove whose only evidence is an available row.
pub(super) fn check_pinned_install_evidence(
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
        let Some(pkg) = cache::lookup_in_mode(Mode::Available, &entry.key)? else {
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
            let Some(pkg) = cache::lookup_in_mode(*mode, &entry.key)? else {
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
        if !installed_evidence_ready(app)? {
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

pub(super) enum UpdateResolution {
    /// No installed row matched; continue with the normal ownership checks.
    Continue,
    /// Use this installed row for an update (Flatpak needs its scope/ref).
    Resolved(Box<Package>),
    /// The package is already current; do not plan anything.
    NoOp,
}

pub(super) fn update_resolution(app: &App, request: &RequestedName) -> Result<UpdateResolution> {
    let installed_index: Vec<cache::IndexEntry> = cache::load_current_index(Mode::Installed)?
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
        let authoritative = cache::load_current_index(Mode::Updates)?.is_some()
            && !app.manager.is_stale(Mode::Updates)?
            && !app.manager.metadata_is_stale(Mode::Updates);
        if !authoritative {
            return Ok(UpdateResolution::Resolved(Box::new(pkg)));
        }
    } else if cache::load_current_index(Mode::Updates)?.is_none()
        || app.manager.is_stale(Mode::Updates)?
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
