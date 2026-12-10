// SPDX-License-Identifier: GPL-2.0-only

//! Explicit package-name resolution: pinned names, cache evidence, backend
//! ownership, install-state checks and Flatpak refs.

use crate::backend::Action;
use crate::cache::{self, Mode};
use crate::error::{AppError, Result};
use crate::model::{BackendId, Package};

use super::refresh::refresh_and_cache;
use super::{App, RefreshPolicy};

mod evidence;
mod matching;
mod owner;
mod request;

use evidence::{
    EvidenceIndex, installed_evidence_error, installed_evidence_ready, load_evidence,
    ownership_evidence_invalid, prepare_evidence,
};
use matching::{best_match, entry_matches_presence, flatpak_ref_error, flatpak_ref_parts};
use owner::{
    UpdateResolution, check_pinned_install_evidence, resolve_owner, update_resolution,
    verify_pinned_records,
};
use request::{RequestedName, parse_requested, validate_requested};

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
        evidence = EvidenceIndex::load(app, mode)?;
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

    let invalid_modes = ownership_evidence_invalid()?;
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
    if action != Action::Install
        && !installed_evidence_ready(app)?
        && flatpak_ref_parts(&request.name).is_none()
    {
        return Err(installed_evidence_error(&request.name));
    }
    if action != Action::Install
        && request.backend.is_none()
        && installed_evidence_ready(app)?
        && flatpak_ref_parts(&request.name).is_none()
    {
        let installed_has = cache::load_current_index(Mode::Installed)?.is_some_and(|index| {
            index
                .iter()
                .any(|entry| entry_matches_presence(entry, &request.name))
        });
        let updates_has = action == Action::Update
            && cache::load_current_index(Mode::Updates)?.is_some_and(|index| {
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
    use super::matching::key_matches_name;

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
