// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{BTreeMap, HashSet};

use super::Flatpak;
use super::parse::installation_id;
use crate::backend::plan_label;
use crate::backend::{Action, Plan};
use crate::model::{BackendId, Package};

impl Flatpak {
    /// Group the selected rows by installation scope. A full upgrade always
    /// asks flatpak which installations exist; deriving scopes from cached
    /// rows would make the plan depend on refresh timing and could skip a
    /// scope that has new metadata or only runtimes.
    fn group_targets(
        &self,
        action: Action,
        packages: &[Package],
        all: bool,
    ) -> std::result::Result<BTreeMap<String, Vec<String>>, String> {
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        if action == Action::Update && all {
            for scope in self.installed_scopes()? {
                groups.entry(scope).or_default();
            }
        } else if packages.is_empty() {
            return Ok(groups);
        } else {
            for pkg in packages {
                let scope = if action == Action::Install {
                    pkg.scope.clone()
                } else {
                    scope_of(pkg).to_string()
                };
                groups
                    .entry(scope)
                    .or_default()
                    .push(flatpak_target(pkg, action));
            }
        }
        Ok(groups)
    }

    fn build_plan(
        &self,
        action: Action,
        all: bool,
        scope: &str,
        names: &[String],
        packages: &[Package],
    ) -> Plan {
        let cmd = self.cfg.flatpak_cmd.clone();
        let scope_flag = scope_flag(scope);
        let scope_label = scope_label(scope);
        let (label, argv) = match action {
            Action::Install => {
                // Preserve origins where known; flatpak accepts a remote only
                // when it is followed by refs.
                let origins: HashSet<&str> = packages
                    .iter()
                    .filter(|pkg| pkg.scope.as_str() == scope && !pkg.scope.is_empty())
                    .map(|pkg| pkg.repo.as_str())
                    .collect();
                let mut argv = vec![
                    cmd.clone(),
                    "install".into(),
                    "-y".into(),
                    "--noninteractive".into(),
                    scope_flag.clone(),
                ];
                if origins.len() == 1
                    && let Some(origin) = origins.iter().next()
                    && !origin.is_empty()
                {
                    argv.push((*origin).to_string());
                }
                argv.extend(names.iter().cloned());
                (
                    format!(
                        "{} ({scope_label})",
                        plan_label("flatpak", "install", names.len(), "app", "apps")
                    ),
                    argv,
                )
            }
            Action::Update if all => (
                format!("flatpak — update all applications and runtimes ({scope_label})"),
                vec![
                    cmd.clone(),
                    "update".into(),
                    "-y".into(),
                    "--noninteractive".into(),
                    scope_flag.clone(),
                ],
            ),
            Action::Update => {
                let mut argv = vec![
                    cmd.clone(),
                    "update".into(),
                    "-y".into(),
                    "--noninteractive".into(),
                    scope_flag.clone(),
                ];
                argv.extend(names.iter().cloned());
                (
                    format!(
                        "{} ({scope_label})",
                        plan_label("flatpak", "update", names.len(), "app", "apps")
                    ),
                    argv,
                )
            }
            Action::Remove => {
                let mut argv = vec![
                    cmd.clone(),
                    "uninstall".into(),
                    "-y".into(),
                    "--noninteractive".into(),
                    scope_flag.clone(),
                ];
                argv.extend(names.iter().cloned());
                (
                    format!(
                        "{} ({scope_label})",
                        plan_label("flatpak", "remove", names.len(), "app", "apps")
                    ),
                    argv,
                )
            }
        };
        finish_plan(Plan::new(BackendId::Flatpak, label, argv), scope)
    }

    /// Deferred runtime cleanup after all selected removals have run.
    fn cleanup_plan(&self, scope: &str, needs_root: bool) -> Plan {
        let mut argv = vec![
            self.cfg.flatpak_cmd.clone(),
            "uninstall".into(),
            "-y".into(),
            "--noninteractive".into(),
            scope_flag(scope),
            "--unused".into(),
        ];
        argv.retain(|arg| !arg.is_empty());
        let mut plan = Plan::new(
            BackendId::Flatpak,
            format!("flatpak — remove unused runtimes ({})", scope_label(scope)),
            argv,
        );
        if needs_root {
            plan = plan.requiring_root();
        }
        plan
    }

    pub(super) fn collect_plans(
        &self,
        action: Action,
        packages: &[Package],
        all: bool,
        remove_deps: bool,
    ) -> std::result::Result<Vec<Plan>, String> {
        let groups = self.group_targets(action, packages, all)?;
        let mut plans = Vec::new();
        let mut cleanup_plans = Vec::new();
        for (scope, mut names) in groups {
            names.sort();
            names.dedup();
            let needs_root = needs_root(&scope);
            plans.push(self.build_plan(action, all, &scope, &names, packages));
            if action == Action::Remove && remove_deps {
                cleanup_plans.push(self.cleanup_plan(&scope, needs_root));
            }
        }
        plans.extend(cleanup_plans);
        Ok(plans)
    }
}

/// The flag that selects one Flatpak installation, or empty for the default.
fn scope_flag(scope: &str) -> String {
    let installation = installation_id(scope);
    if installation.is_empty() {
        // An available row does not identify an installation. Let Flatpak
        // choose its configured default rather than inventing a system scope.
        String::new()
    } else if installation == "user" {
        "--user".to_string()
    } else if installation == "system" {
        "--system".to_string()
    } else {
        // `--installation=NAME` takes the installation id, not the
        // `system (<id>)` display string from `flatpak list`.
        format!("--installation={installation}")
    }
}

fn scope_label(scope: &str) -> String {
    if scope.is_empty() {
        "default installation".to_string()
    } else {
        scope.to_string()
    }
}

/// Flatpak only has one user installation; every known non-user scope,
/// including a named non-default installation, is system-wide.
fn needs_root(scope: &str) -> bool {
    !scope.is_empty() && scope != "user"
}

fn finish_plan(mut plan: Plan, scope: &str) -> Plan {
    plan.argv.retain(|arg| !arg.is_empty());
    if needs_root(scope) {
        plan = plan.requiring_root();
    }
    plan
}

fn scope_of(pkg: &Package) -> &str {
    if pkg.scope.is_empty() {
        "system"
    } else {
        &pkg.scope
    }
}

fn branch_of(pkg: &Package) -> &str {
    pkg.branch().unwrap_or("")
}

/// What to pass to Flatpak for this row. Install resolves a bare app ID;
/// selective update/remove must name the installed ref so two branches of the
/// same application remain distinct targets.
fn flatpak_target(pkg: &Package, action: Action) -> String {
    if action == Action::Install {
        return pkg.name.clone();
    }
    let branch = branch_of(pkg);
    if branch.is_empty() || pkg.arch.is_empty() {
        pkg.name.clone()
    } else {
        format!("{}/{}/{}", pkg.name, pkg.arch, branch)
    }
}
