// SPDX-License-Identifier: GPL-2.0-only

//! Parsing and static validation of explicit package names.

use crate::error::{AppError, Result};
use crate::model::BackendId;

use super::App;
use super::matching::is_runtime_ref;

/// A package name the user asked for, optionally pinned to a backend
/// (`aur:foo`).
pub(super) struct RequestedName {
    pub(super) backend: Option<BackendId>,
    pub(super) name: String,
}

pub(super) fn parse_requested(app: &App, names: &[String]) -> Vec<RequestedName> {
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

pub(super) fn validate_requested(
    app: &App,
    requested: &[RequestedName],
    names: &[String],
) -> Result<()> {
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
