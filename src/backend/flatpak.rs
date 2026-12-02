// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{BTreeMap, HashMap, HashSet};

use super::{Action, Backend, Config, Plan};
use crate::cache::Mode;
use crate::model::{BackendId, Package, Status};
use crate::util::count_label;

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

impl InstalledApp {
    fn version_or_branch(&self) -> String {
        if self.version.is_empty() {
            self.branch.clone()
        } else {
            self.version.clone()
        }
    }

    fn description(&self) -> String {
        if self.name.is_empty() {
            format!("Flatpak application ({})", self.branch)
        } else {
            format!("{} · {}", self.name, self.branch)
        }
    }

    fn cache_key(&self) -> String {
        format!(
            "flatpak:{}:{}:{}:{}:{}",
            self.origin, self.installation, self.application, self.branch, self.arch
        )
    }
}

impl Flatpak {
    pub fn new(cfg: Config) -> Self {
        Self { cfg }
    }

    fn installed_apps(&self) -> std::result::Result<Vec<InstalledApp>, String> {
        let output = super::run_text(
            &self.cfg.flatpak_cmd,
            &[
                "list",
                "--app",
                "--columns=application,name,version,origin,installation,branch,arch",
            ],
        )?;
        Ok(parse_installed_apps(&output))
    }

    /// Every installation that has an installed ref, including runtimes.
    ///
    /// A full `flatpak update` also updates runtimes, so deriving the scopes
    /// from applications alone can skip an installation that only contains
    /// runtimes. A failed `flatpak list` is propagated: silently falling back
    /// after an operational failure would produce a plan that claims to cover
    /// every installation while skipping some. When the command succeeds but
    /// ignores the single-column request, parse the returned full rows directly
    /// so runtime-only scopes are not lost; refuse to guess if the layout is
    /// unrecognized.
    fn installed_scopes(&self) -> std::result::Result<Vec<String>, String> {
        let output = super::run_text(&self.cfg.flatpak_cmd, &["list", "--columns=installation"])?;
        let mut scopes = Vec::new();
        for line in output.lines() {
            let scope = line.trim();
            // Full rows in the compatibility response have tabs; installation
            // names do not. Named installations are valid Flatpak scope targets
            // too, not just system/user.
            if !scope.is_empty()
                && scope != "installation"
                && !scope.contains('\t')
                && !scopes.iter().any(|known| known == scope)
            {
                scopes.push(scope.to_string());
            }
        }
        if !scopes.is_empty() {
            return Ok(scopes);
        }
        if output.trim().is_empty() {
            return Ok(Vec::new());
        }
        // Some fake/older implementations return a full tab-separated listing
        // regardless of `--columns`. Accept both layouts that can appear: the
        // seven-column app layout requested by `installed_apps`, and Flatpak's
        // six-column default (`name, application, version, branch, origin,
        // installation`). Including runtime rows keeps runtime-only scopes.
        scopes = installation_scopes_from_listing(&output);
        if scopes.is_empty() {
            return Err(format!(
                "{} list --columns=installation returned an unrecognized listing; cannot determine every installed scope",
                self.cfg.flatpak_cmd
            ));
        }
        Ok(scopes)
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
        let output = super::run_text(&self.cfg.flatpak_cmd, &args)?;
        Ok(parse_available_refs(&output))
    }

    fn installed_by_app(&self) -> std::result::Result<HashMap<String, Vec<InstalledApp>>, String> {
        let mut by_app: HashMap<String, Vec<InstalledApp>> = HashMap::new();
        for app in self.installed_apps()? {
            by_app.entry(app.application.clone()).or_default().push(app);
        }
        Ok(by_app)
    }

    fn refs_by_app(
        &self,
        updates_only: bool,
    ) -> std::result::Result<BTreeMap<String, Vec<AvailableRef>>, String> {
        let mut by_app: BTreeMap<String, Vec<AvailableRef>> = BTreeMap::new();
        for reference in self.available_refs(updates_only)? {
            by_app
                .entry(reference.application.clone())
                .or_default()
                .push(reference);
        }
        Ok(by_app)
    }

    fn list_available(&self, sink: &mut dyn FnMut(Package)) -> std::result::Result<usize, String> {
        let installed = self.installed_by_app()?;

        // The app ID is Flatpak's package identity. One cache row per app;
        // remote/version resolution is left to Flatpak and is shown on demand
        // with `flatpak search`.
        let mut count = 0;
        for (application, references) in self.refs_by_app(false)? {
            let Some(reference) = references.first() else {
                continue;
            };
            let mut pkg = make_package(reference, "", Status::Available, false);
            pkg.repo.clear();
            pkg.scope.clear();
            pkg.version.clear();
            pkg.key = format!("flatpak:::{}", application);
            if let Some(app) = installed.get(&application).and_then(|apps| apps.first()) {
                let version = app.version_or_branch();
                pkg.status = Status::Installed;
                pkg.version = version.clone();
                pkg.installed_version = Some(version);
            }
            count += 1;
            sink(pkg);
        }
        Ok(count)
    }

    fn list_installed(&self, sink: &mut dyn FnMut(Package)) -> std::result::Result<usize, String> {
        let apps = self.installed_apps()?;
        let count = apps.len();
        for app in apps {
            let version = app.version_or_branch();
            let mut pkg = Package::new(
                BackendId::Flatpak,
                &app.origin,
                &app.installation,
                &app.application,
                version.clone(),
            );
            pkg.status = Status::Installed;
            pkg.installed_version = Some(version);
            pkg.description = app.description();
            pkg.arch = app.arch.clone();
            pkg.key = app.cache_key();
            pkg.extra.push(("App ID".into(), app.application.clone()));
            pkg.extra.push(("Branch".into(), app.branch.clone()));
            pkg.extra
                .push(("Installation".into(), app.installation.clone()));
            sink(pkg);
        }
        Ok(count)
    }

    fn list_updates(&self, sink: &mut dyn FnMut(Package)) -> std::result::Result<usize, String> {
        let installed = self.installed_by_app()?;
        let mut packages = Vec::new();
        for (application, references) in self.refs_by_app(true)? {
            let Some(reference) = references.first() else {
                continue;
            };
            let Some(apps) = installed.get(&application) else {
                continue;
            };
            for app in apps {
                let from = app.version_or_branch();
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

/// Installation scopes from a full tab-separated `flatpak list` response.
///
/// Supports the seven-column app layout requested by `installed_apps` and
/// Flatpak's six-column default. Any other shape is ignored so callers can
/// refuse to guess; the caller still errors if no scope was found.
fn installation_scopes_from_listing(output: &str) -> Vec<String> {
    let mut scopes = Vec::new();
    for line in output.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let installation = match fields.len() {
            // application, name, version, origin, installation, branch, arch
            7 => fields[4],
            // name, application, version, branch, origin, installation
            6 => fields[5],
            _ => continue,
        };
        let scope = installation.trim();
        let scope = if scope.is_empty() { "system" } else { scope };
        if !scope.eq_ignore_ascii_case("installation") && !scopes.iter().any(|known| known == scope)
        {
            scopes.push(scope.to_string());
        }
    }
    scopes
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
            Mode::Available => self.list_available(sink),
            Mode::Installed => self.list_installed(sink),
            Mode::Updates => self.list_updates(sink),
        }
    }

    fn plans(
        &self,
        action: Action,
        packages: &[Package],
        all: bool,
    ) -> std::result::Result<Vec<Plan>, String> {
        let cmd = self.cfg.flatpak_cmd.clone();
        // Group by installation scope. A full upgrade always asks flatpak
        // which installations exist: deriving the scopes from whatever rows
        // happened to be cached makes the plan depend on refresh timing and
        // can skip a scope that has new metadata or only runtimes. Enumeration
        // failures are propagated instead of silently narrowing the plan.
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        if action == Action::Update && all {
            for scope in self.installed_scopes()? {
                groups.entry(scope).or_default();
            }
        } else if packages.is_empty() {
            return Ok(Vec::new());
        } else {
            for pkg in packages {
                groups
                    .entry(scope_of(pkg).to_string())
                    .or_default()
                    .push(pkg.name.clone());
            }
        }

        let mut plans = Vec::new();
        for (scope, mut names) in groups {
            names.sort();
            names.dedup();
            let scope_flag = if scope == "user" {
                "--user".to_string()
            } else if scope == "system" {
                "--system".to_string()
            } else {
                // `--installation=NAME` addresses a non-default system-wide
                // Flatpak installation, so it is not a user installation.
                format!("--installation={scope}")
            };
            let (label, argv) = match action {
                Action::Install => {
                    // Preserve origins where known; flatpak accepts a remote
                    // only when it is followed by refs.
                    let origins: HashSet<&str> = packages
                        .iter()
                        .filter(|pkg| scope_of(pkg) == scope)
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
                    argv.extend(names.clone());
                    (
                        format!(
                            "flatpak — install {} ({scope})",
                            count_label(names.len(), "app", "apps")
                        ),
                        argv,
                    )
                }
                Action::Update if all => (
                    format!("flatpak — update all applications and runtimes ({scope})"),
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
                    argv.extend(names.clone());
                    (
                        format!(
                            "flatpak — update {} ({scope})",
                            count_label(names.len(), "app", "apps")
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
                    argv.extend(names.clone());
                    (
                        format!(
                            "flatpak — remove {} ({scope})",
                            count_label(names.len(), "app", "apps")
                        ),
                        argv,
                    )
                }
            };
            let mut plan = Plan::new(BackendId::Flatpak, label, argv);
            // Flatpak only has one user installation; every other scope,
            // including a named non-default installation, is system-wide.
            if scope != "user" {
                plan = plan.requiring_root();
            }
            plans.push(plan);
        }
        Ok(plans)
    }
}

fn scope_of(pkg: &Package) -> &str {
    if pkg.scope.is_empty() {
        "system"
    } else {
        &pkg.scope
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_listing_parses_both_known_layouts() {
        // The app layout that `installed_apps` asks for.
        let app_layout = "org.example.App\tExample\t1.0\tflathub\tsystem\tstable\tx86_64\n";
        assert_eq!(
            installation_scopes_from_listing(app_layout),
            vec!["system".to_string()]
        );

        // Flatpak's actual default when `--columns` is ignored: runtimes and
        // apps share the same layout, and the installation is the last field.
        let default_layout = concat!(
            "Example\torg.example.App\t1.0\tstable\tflathub\tsystem\n",
            "Platform\torg.freedesktop.Platform\t1.0\tstable\tflathub\tuser\n",
        );
        assert_eq!(
            installation_scopes_from_listing(default_layout),
            vec!["system".to_string(), "user".to_string()]
        );
    }

    #[test]
    fn fallback_listing_ignores_unknown_shapes_and_duplicate_scopes() {
        assert!(installation_scopes_from_listing("system\n") == Vec::<String>::new());
        let repeated = concat!(
            "A\torg.example.A\t1.0\tstable\tflathub\tsystem\n",
            "B\torg.example.B\t1.0\tstable\tflathub\tsystem\n",
        );
        assert_eq!(
            installation_scopes_from_listing(repeated),
            vec!["system".to_string()]
        );
    }
}
