// SPDX-License-Identifier: GPL-2.0-only

//! Manager queries that enrich the confirmation table.

use super::App;
use crate::model::{BackendId, Package, Status};
use crate::util::run_capture;

/// Fill in the version and source the manager would actually use.
///
/// This is display-only: the plan is still built from names, and the manager
/// resolves repositories, versions and dependencies itself.
pub(super) fn resolve(app: &App, packages: &mut [Package]) {
    resolve_pacman(app, packages);
    resolve_flatpak(app, packages);
}

/// Ask pacman which package it would install for each selected name.
///
/// `-Si` reports the repository's stanza without running a transaction.
/// `-Sp` would fail here whenever the fresh scratch DB and the stale local DB
/// disagree about dependencies, which is exactly the update scenario this
/// table is for.
fn resolve_pacman(app: &App, packages: &mut [Package]) {
    let dbpath = crate::backend::pacman::fresh_sync_db();
    for pkg in packages.iter_mut() {
        if pkg.backend != BackendId::Pacman || pkg.is_all_marker() {
            continue;
        }
        let is_update = matches!(pkg.status, Status::Upgrade { .. });
        let mut args = vec!["-Si".to_string()];
        if let Some(dbpath) = &dbpath {
            args.push("--dbpath".into());
            args.push(dbpath.display().to_string());
        }
        args.push(pkg.name.clone());
        let Ok(output) = run_capture(&app.config.pacman_cmd, &args) else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let mut repo = None;
        let mut version = None;
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            match key.trim() {
                "Repository" => repo = Some(value.trim().to_string()),
                "Version" => version = Some(value.trim().to_string()),
                _ => {}
            }
        }
        if let Some(repo) = repo {
            pkg.repo = repo;
        }
        if let Some(version) = version
            && (!is_update || dbpath.is_some())
        {
            pkg.version = version;
        }
    }
}

/// Ask Flatpak to resolve a bare app ID to its current version and remote.
fn resolve_flatpak(app: &App, packages: &mut [Package]) {
    for pkg in packages.iter_mut() {
        if pkg.backend != BackendId::Flatpak || !pkg.version.is_empty() {
            continue;
        }
        let args = vec![
            "search".to_string(),
            "--columns=application,name,version,branch,remotes".to_string(),
            pkg.name.clone(),
        ];
        let Ok(output) = run_capture(&app.config.flatpak_cmd, &args) else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() >= 5 && fields[0] == pkg.name {
                pkg.version = fields[2].to_string();
                pkg.repo = fields[4].to_string();
                break;
            }
        }
    }
}
