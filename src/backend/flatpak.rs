// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{BTreeMap, HashMap, HashSet};

use super::{Action, Backend, Config, Plan};
use crate::cache::Mode;
use crate::model::{BackendId, Package, Status};
use crate::util::run_capture;

pub struct Flatpak {
    cfg: Config,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    pub application: String,
    pub name: String,
    pub version: String,
    pub origin: String,
    pub installation: String,
    pub branch: String,
    pub arch: String,
}

impl Flatpak {
    pub fn new(cfg: Config) -> Self {
        Self { cfg }
    }

    fn run(&self, args: &[&str]) -> std::result::Result<String, String> {
        let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let output = run_capture(&self.cfg.flatpak_cmd, &owned).map_err(|e| e.to_string())?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "{} {} failed: {}",
                self.cfg.flatpak_cmd,
                args.join(" "),
                stderr.trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn installed_apps(&self) -> std::result::Result<Vec<InstalledApp>, String> {
        let output = self.run(&[
            "list",
            "--app",
            "--columns=application,name,version,origin,installation,branch,arch",
        ])?;
        Ok(parse_installed_apps(&output))
    }

    fn available_refs(&self, updates_only: bool) -> std::result::Result<Vec<AvailableRef>, String> {
        let mut args = vec![
            "remote-ls",
            "--app",
            "--columns=application,name,version,origin,branch,arch",
        ];
        if updates_only {
            args.push("--updates");
        }
        let output = self.run(&args)?;
        Ok(parse_available_refs(&output))
    }
}

/// Parse `flatpak list --app --columns=...` output.
pub fn parse_installed_apps(output: &str) -> Vec<InstalledApp> {
    let mut apps = Vec::new();
    for line in output.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 7 || f[0].is_empty() {
            continue;
        }
        apps.push(InstalledApp {
            application: f[0].to_string(),
            name: f[1].to_string(),
            version: f[2].to_string(),
            origin: f[3].to_string(),
            installation: if f[4].is_empty() {
                "system".to_string()
            } else {
                f[4].to_string()
            },
            branch: f[5].to_string(),
            arch: f[6].to_string(),
        });
    }
    apps
}

/// Parse `flatpak remote-ls --app --columns=...` output.
pub fn parse_available_refs(output: &str) -> Vec<AvailableRef> {
    let mut refs = Vec::new();
    for line in output.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 6 || f[0].is_empty() {
            continue;
        }
        refs.push(AvailableRef {
            application: f[0].to_string(),
            name: f[1].to_string(),
            version: f[2].to_string(),
            origin: f[3].to_string(),
            branch: f[4].to_string(),
            arch: f[5].to_string(),
        });
    }
    refs
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableRef {
    pub application: String,
    pub name: String,
    pub version: String,
    pub origin: String,
    pub branch: String,
    pub arch: String,
}

fn make_package(reference: &AvailableRef, scope: &str, status: Status, installed: bool) -> Package {
    let version = if reference.version.is_empty() {
        reference.branch.clone()
    } else {
        reference.version.clone()
    };
    let mut pkg = Package::new(
        BackendId::Flatpak,
        &reference.origin,
        scope,
        &reference.application,
        version,
    );
    pkg.status = status;
    pkg.description = if reference.name.is_empty() {
        format!("Flatpak application ({})", reference.branch)
    } else {
        format!("{} · {}", reference.name, reference.branch)
    };
    pkg.arch = reference.arch.clone();
    pkg.extra
        .push(("App ID".into(), reference.application.clone()));
    pkg.extra.push(("Branch".into(), reference.branch.clone()));
    pkg.extra.push(("Installation".into(), scope.to_string()));
    if installed {
        pkg.installed_version = Some(pkg.version.clone());
    }
    pkg
}

impl Backend for Flatpak {
    fn id(&self) -> BackendId {
        BackendId::Flatpak
    }

    fn is_available(&self) -> bool {
        crate::util::command_exists(&self.cfg.flatpak_cmd)
    }

    fn list(
        &self,
        mode: Mode,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, String> {
        match mode {
            Mode::Available => {
                let installed = self.installed_apps().unwrap_or_default();
                let installed_map: HashMap<&str, Vec<&InstalledApp>> = {
                    let mut map: HashMap<&str, Vec<&InstalledApp>> = HashMap::new();
                    for app in &installed {
                        map.entry(app.application.as_str()).or_default().push(app);
                    }
                    map
                };

                // The app ID is Flatpak's package identity. One cache row per
                // app; remote/version resolution is left to Flatpak and is
                // shown on demand with `flatpak search`.
                let mut by_app: BTreeMap<String, Vec<AvailableRef>> = BTreeMap::new();
                for reference in self.available_refs(false)? {
                    by_app
                        .entry(reference.application.clone())
                        .or_default()
                        .push(reference);
                }

                let mut count = 0;
                for (application, refs) in by_app {
                    let Some(reference) = refs.first() else {
                        continue;
                    };
                    let mut pkg = make_package(reference, "", Status::Available, false);
                    pkg.repo.clear();
                    pkg.scope.clear();
                    pkg.version.clear();
                    pkg.key = format!("flatpak:::{}", application);
                    if let Some(entries) = installed_map.get(application.as_str()) {
                        let entry = entries.first().expect("installed entry");
                        let installed_version = if entry.version.is_empty() {
                            entry.branch.clone()
                        } else {
                            entry.version.clone()
                        };
                        pkg.status = Status::Installed;
                        pkg.version = installed_version.clone();
                        pkg.installed_version = Some(installed_version);
                    }
                    count += 1;
                    sink(pkg);
                }
                Ok(count)
            }
            Mode::Installed => {
                let apps = self.installed_apps()?;
                let count = apps.len();
                for app in apps {
                    let version = if app.version.is_empty() {
                        app.branch.clone()
                    } else {
                        app.version.clone()
                    };
                    let mut pkg = Package::new(
                        BackendId::Flatpak,
                        &app.origin,
                        &app.installation,
                        &app.application,
                        version.clone(),
                    );
                    pkg.status = Status::Installed;
                    pkg.installed_version = Some(version);
                    pkg.description = if app.name.is_empty() {
                        format!("Flatpak application ({})", app.branch)
                    } else {
                        format!("{} · {}", app.name, app.branch)
                    };
                    pkg.arch = app.arch.clone();
                    pkg.key = format!(
                        "flatpak:{}:{}:{}:{}:{}",
                        app.origin, app.installation, app.application, app.branch, app.arch
                    );
                    pkg.extra.push(("App ID".into(), app.application.clone()));
                    pkg.extra.push(("Branch".into(), app.branch.clone()));
                    pkg.extra
                        .push(("Installation".into(), app.installation.clone()));
                    sink(pkg);
                }
                Ok(count)
            }
            Mode::Updates => {
                let installed = self.installed_apps()?;
                let installed_map: HashMap<&str, Vec<&InstalledApp>> = {
                    let mut map: HashMap<&str, Vec<&InstalledApp>> = HashMap::new();
                    for app in &installed {
                        map.entry(app.application.as_str()).or_default().push(app);
                    }
                    map
                };
                let mut by_app: BTreeMap<String, Vec<AvailableRef>> = BTreeMap::new();
                for reference in self.available_refs(true)? {
                    by_app
                        .entry(reference.application.clone())
                        .or_default()
                        .push(reference);
                }
                let mut packages = Vec::new();
                for (application, refs) in by_app {
                    let Some(reference) = refs.first() else {
                        continue;
                    };
                    let Some(apps) = installed_map.get(application.as_str()) else {
                        continue;
                    };
                    for app in apps {
                        let from = if app.version.is_empty() {
                            app.branch.clone()
                        } else {
                            app.version.clone()
                        };
                        let mut pkg = make_package(
                            reference,
                            &app.installation,
                            Status::Upgrade { from: from.clone() },
                            false,
                        );
                        pkg.key = format!(
                            "flatpak:{}:{}:{}:{}:{}",
                            reference.origin,
                            app.installation,
                            reference.application,
                            reference.branch,
                            reference.arch
                        );
                        pkg.installed_version = Some(from);
                        packages.push(pkg);
                    }
                }
                packages.sort_by(|a, b| a.name.cmp(&b.name));
                let count = packages.len();
                for pkg in packages {
                    sink(pkg);
                }
                Ok(count)
            }
        }
    }

    fn plans(
        &self,
        action: Action,
        packages: &[Package],
        all: bool,
    ) -> std::result::Result<Vec<Plan>, String> {
        let cmd = self.cfg.flatpak_cmd.clone();
        if packages.is_empty() {
            return Ok(Vec::new());
        }
        // Group by installation scope.
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for pkg in packages {
            let scope = if pkg.scope.is_empty() {
                "system".to_string()
            } else {
                pkg.scope.clone()
            };
            groups.entry(scope).or_default().push(pkg.name.clone());
        }

        let mut plans = Vec::new();
        for (scope, mut names) in groups {
            names.sort();
            names.dedup();
            let scope_flag = if scope == "user" {
                "--user"
            } else {
                "--system"
            };
            let (label, argv) = match action {
                Action::Install => {
                    // Preserve origins where known; flatpak accepts a remote
                    // only when it is followed by refs.
                    let origins: HashSet<String> = packages
                        .iter()
                        .filter(|p| {
                            let s = if p.scope.is_empty() {
                                "system"
                            } else {
                                &p.scope
                            };
                            s == scope
                        })
                        .map(|p| p.repo.clone())
                        .collect();
                    let mut argv = vec![
                        cmd.clone(),
                        "install".into(),
                        "-y".into(),
                        "--noninteractive".into(),
                        scope_flag.into(),
                    ];
                    if origins.len() == 1
                        && let Some(origin) = origins.iter().next()
                        && !origin.is_empty()
                    {
                        argv.push(origin.clone());
                    }
                    argv.extend(names.clone());
                    (
                        format!("flatpak — install {} app(s) ({scope})", names.len()),
                        argv,
                    )
                }
                Action::Update if all => (
                    format!("flatpak — update all applications ({scope})"),
                    vec![
                        cmd.clone(),
                        "update".into(),
                        "-y".into(),
                        "--noninteractive".into(),
                        scope_flag.into(),
                    ],
                ),
                Action::Update => {
                    let mut argv = vec![
                        cmd.clone(),
                        "update".into(),
                        "-y".into(),
                        "--noninteractive".into(),
                        scope_flag.into(),
                    ];
                    argv.extend(names.clone());
                    (
                        format!("flatpak — update {} app(s) ({scope})", names.len()),
                        argv,
                    )
                }
                Action::Remove => {
                    let mut argv = vec![
                        cmd.clone(),
                        "uninstall".into(),
                        "-y".into(),
                        "--noninteractive".into(),
                        scope_flag.into(),
                    ];
                    argv.extend(names.clone());
                    (
                        format!("flatpak — remove {} app(s) ({scope})", names.len()),
                        argv,
                    )
                }
            };
            let mut plan = Plan::new(BackendId::Flatpak, label, argv);
            plan.sudo = scope != "user";
            plan.needs_auth = plan.sudo;
            plans.push(plan);
        }
        Ok(plans)
    }
}
