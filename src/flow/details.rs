// SPDX-License-Identifier: GPL-2.0-only

//! Manager queries that enrich the confirmation table.

use std::collections::HashMap;

use super::App;
use crate::model::{BackendId, Package};
use crate::util::{run_capture, run_capture_env};

/// Fill in the version and source the manager would actually use.
///
/// This is display-only: the plan is still built from names, and the manager
/// resolves repositories, versions and dependencies itself.
pub(super) fn resolve(app: &App, packages: &mut [Package]) {
    resolve_pacman(app, packages);
    resolve_flatpak(app, packages);
}

/// Ask pacman which package it would install for the selected names.
///
/// `-Si` reports the repository's stanza without running a transaction. One
/// call is made per batch of names instead of one call per package: pacman
/// loads and parses the sync databases for every invocation, so selecting a
/// large set was dominated by process startup.
fn resolve_pacman(app: &App, packages: &mut [Package]) {
    let mut names: Vec<String> = packages
        .iter()
        .filter(|pkg| pkg.backend == BackendId::Pacman && !pkg.is_all_marker())
        .map(|pkg| pkg.name.clone())
        .filter(|name| !name.is_empty())
        .collect();
    names.sort();
    names.dedup();
    if names.is_empty() {
        return;
    }

    let dbpath = crate::backend::pacman::fresh_sync_db(&app.config.checkupdates_cmd);
    let mut resolved: HashMap<String, (String, String)> = HashMap::new();
    // Keep well below common ARG_MAX limits even for long package names.
    for batch in names.chunks(50) {
        let mut args = vec!["-Si".to_string()];
        if let Some(dbpath) = &dbpath {
            args.push("--dbpath".into());
            args.push(dbpath.path().display().to_string());
        }
        args.extend(batch.iter().cloned());
        let Ok(output) = run_capture_env(
            &app.config.pacman_cmd,
            &args,
            &[("LC_ALL", "C".into()), ("LANG", "C".into())],
        ) else {
            continue;
        };
        // `-Si` can print valid stanzas and still exit non-zero when one name
        // is unknown. Use whatever pacman resolved.
        if output.stdout.is_empty() {
            continue;
        }
        for (name, repo, version) in parse_info_stanzas(&String::from_utf8_lossy(&output.stdout)) {
            // pacman installs the first matching repository (the highest
            // priority one); keep that stanza instead of the last.
            resolved.entry(name).or_insert((repo, version));
        }
    }

    for pkg in packages.iter_mut() {
        if pkg.backend != BackendId::Pacman || pkg.is_all_marker() {
            continue;
        }
        if let Some((repo, version)) = resolved.get(&pkg.name) {
            pkg.repo = repo.clone();
            if !version.is_empty() {
                pkg.version = version.clone();
            }
        }
    }
}

/// Parse the `Key : Value` stanzas printed by `pacman -Si`.
///
/// Returns `(name, repository, version)` for every complete stanza. When a
/// name occurs in more than one repository, callers keep the first stanza,
/// matching pacman's repository priority.
fn parse_info_stanzas(output: &str) -> Vec<(String, String, String)> {
    let mut resolved = Vec::new();
    let mut name = None;
    let mut repo = None;
    let mut version = None;
    for line in output.lines() {
        if line.trim().is_empty() {
            if let Some(name) = name.take() {
                resolved.push((
                    name,
                    repo.take().unwrap_or_default(),
                    version.take().unwrap_or_default(),
                ));
            }
            repo = None;
            version = None;
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim() {
            "Name" => name = Some(value.trim().to_string()),
            "Repository" => repo = Some(value.trim().to_string()),
            "Version" => version = Some(value.trim().to_string()),
            _ => {}
        }
    }
    if let Some(name) = name {
        resolved.push((name, repo.unwrap_or_default(), version.unwrap_or_default()));
    }
    resolved
}

/// Ask Flatpak to resolve an install candidate to its current version and
/// remote. A cached installed version must not be reused for an install: the
/// manager may fetch a different remote candidate.
fn resolve_flatpak(app: &App, packages: &mut [Package]) {
    for pkg in packages.iter_mut() {
        if pkg.backend != BackendId::Flatpak {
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
                // flatpak search returns all remotes comma-joined; a remote
                // argument must be exactly one name.
                let remotes: Vec<&str> = fields[4]
                    .split(',')
                    .map(str::trim)
                    .filter(|remote| !remote.is_empty())
                    .collect();
                pkg.repo = if remotes.len() == 1 {
                    remotes[0].to_string()
                } else {
                    String::new()
                };
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_info_stanzas;

    #[test]
    fn multiple_repositories_keep_the_first_stanza() {
        let output = "Repository      : cachyos-extra-znver4\nName            : 0ad\nVersion         : 0.28.0-3.1\n\nRepository      : extra\nName            : 0ad\nVersion         : 0.28.0-3\n\n";
        let stanzas = parse_info_stanzas(output);
        assert_eq!(stanzas.len(), 2);
        assert_eq!(stanzas[0].1, "cachyos-extra-znver4");
        assert_eq!(stanzas[0].2, "0.28.0-3.1");
    }
}
