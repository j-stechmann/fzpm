// SPDX-License-Identifier: GPL-2.0-only

//! Key/name matching, Flatpak ref parsing and candidate selection.

use crate::backend::Action;
use crate::cache::{self, Mode};
use crate::error::{AppError, Result};
use crate::model::{BackendId, Package};

pub(super) fn key_matches_name(key: &str, name: &str) -> bool {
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

pub(super) fn entry_matches_name(entry: &cache::IndexEntry, name: &str) -> bool {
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
pub(super) fn entry_matches_presence(entry: &cache::IndexEntry, name: &str) -> bool {
    entry_matches_name(entry, name)
        || (crate::key::backend(&entry.key) == Some(BackendId::Apt)
            && name
                .rsplit_once(':')
                .is_some_and(|(base, _)| entry.name == base))
}

pub(super) fn is_runtime_ref(name: &str) -> bool {
    let parts: Vec<&str> = name.split('/').collect();
    parts.len() == 4 && parts[0] == "runtime"
}

pub(super) fn flatpak_ref_parts(name: &str) -> Option<(&str, &str, &str)> {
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

pub(super) fn flatpak_ref_error(action: Action, name: &str, mode: Mode) -> AppError {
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

pub(super) fn best_match(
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
        let Some(pkg) = cache::lookup_in_mode(mode, &entry.key)? else {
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
