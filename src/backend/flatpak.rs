// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{BTreeMap, HashMap};

use super::{Action, Backend, BackendError, CommandSpec, FlatpakConfig, Plan, Preview};
use crate::model::{BackendId, EXTRA_APP_ID, EXTRA_BRANCH, EXTRA_INSTALLATION, Package, Status};
use crate::util::run_capture;

mod parse;
mod plan;

pub use parse::{
    AvailableRef, InstalledApp, installation_scopes_from_json, parse_available_refs,
    parse_available_refs_json, parse_installed_apps, parse_installed_apps_json,
};

use parse::{
    AVAILABLE_COLUMNS, INSTALLED_COLUMNS, data_line_count, looks_like_ref, plausible_application,
    plausible_arch, single_column_output_is_clean, single_column_scopes, unexpected_header,
};

pub struct Flatpak {
    cfg: FlatpakConfig,
}

impl Flatpak {
    pub fn new(cfg: FlatpakConfig) -> Self {
        Self { cfg }
    }

    fn installed_apps(&self) -> std::result::Result<Vec<InstalledApp>, String> {
        if let Ok(json) = super::run_text_env(
            &self.cfg.flatpak_cmd,
            &["list", "--app", "--json"],
            &[("LC_ALL", "C".into()), ("LANG", "C".into())],
        ) && !json.trim().is_empty()
            && let Ok(apps) = parse_installed_apps_json(&json)
        {
            return Ok(apps);
        }
        let output = super::run_text_env(
            &self.cfg.flatpak_cmd,
            &[
                "list",
                "--app",
                "--columns=application,name,version,origin,installation,branch,arch",
            ],
            &[("LC_ALL", "C".into()), ("LANG", "C".into())],
        )?;
        if unexpected_header(&output, INSTALLED_COLUMNS) {
            return Err(format!(
                "{} list --app did not honor --columns and its JSON listing was unavailable; cannot read installed applications",
                self.cfg.flatpak_cmd
            ));
        }
        let apps = parse_installed_apps(&output);
        if apps.len() != data_line_count(&output, INSTALLED_COLUMNS)
            || apps.iter().any(|app| {
                !plausible_application(&app.application)
                    || app.installation.is_empty()
                    || app.branch.is_empty()
                    || !plausible_arch(&app.arch)
            })
        {
            return Err(format!(
                "{} list --app returned rows that do not match the requested columns; cannot read installed applications",
                self.cfg.flatpak_cmd
            ));
        }
        Ok(apps)
    }

    /// Every installation that has an installed ref, including runtimes.
    ///
    /// A full `flatpak update` also updates runtimes, so deriving the scopes
    /// from applications alone can skip an installation that only contains
    /// runtimes. A failed `flatpak list` is propagated: silently falling back
    /// after an operational failure would produce a plan that claims to cover
    /// every installation while skipping some. When the command succeeds but
    /// ignores the single-column request, ask for JSON so the installation is
    /// identified by field name rather than a version-dependent column order;
    /// refuse to guess if even that cannot identify the scope.
    fn installed_scopes(&self) -> std::result::Result<Vec<String>, String> {
        // Prefer JSON: it identifies the installation by field name and is not
        // affected by a data-dependent text layout. Force a stable locale so
        // the field names themselves are not localized.
        if let Ok(json) = super::run_text_env(
            &self.cfg.flatpak_cmd,
            &["list", "--json"],
            &[("LC_ALL", "C".into()), ("LANG", "C".into())],
        ) && !json.trim().is_empty()
            && let Ok(Some(scopes)) = installation_scopes_from_json(&json)
        {
            return Ok(scopes);
        }

        let output = super::run_text_env(
            &self.cfg.flatpak_cmd,
            &["list", "--columns=installation"],
            &[("LC_ALL", "C".into()), ("LANG", "C".into())],
        )?;
        if output.trim().is_empty() {
            return Ok(Vec::new());
        }
        let scopes = single_column_scopes(&output);
        if single_column_output_is_clean(&output) {
            return Ok(scopes);
        }

        // The text layout is not understood and the JSON listing did not
        // identify the installation. Probing only --user/--system would
        // silently skip named installations, so fail closed.
        Err(format!(
            "{} list --columns=installation was ignored and its JSON listing does not identify the installation; cannot determine every installed scope (including named installations)",
            self.cfg.flatpak_cmd
        ))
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
        let mut json_args = vec!["remote-ls", "--app", "--json"];
        if updates_only {
            json_args.push("--updates");
        }
        if let Ok(json) = super::run_text_env(
            &self.cfg.flatpak_cmd,
            &json_args,
            &[("LC_ALL", "C".into()), ("LANG", "C".into())],
        ) && !json.trim().is_empty()
            && let Ok(refs) = parse_available_refs_json(&json)
        {
            return Ok(refs);
        }
        let output = super::run_text_env(
            &self.cfg.flatpak_cmd,
            &args,
            &[("LC_ALL", "C".into()), ("LANG", "C".into())],
        )?;
        let columns = "application,name,version,origin,branch,arch";
        if unexpected_header(&output, columns) {
            return Err(format!(
                "{} remote-ls did not honor --columns and its JSON listing was unavailable; cannot read available applications",
                self.cfg.flatpak_cmd
            ));
        }
        let refs = parse_available_refs(&output);
        if refs.len() != data_line_count(&output, AVAILABLE_COLUMNS)
            || refs.iter().any(|reference| !looks_like_ref(reference))
        {
            return Err(format!(
                "{} remote-ls returned rows that do not match the requested columns; cannot read available applications",
                self.cfg.flatpak_cmd
            ));
        }
        Ok(refs)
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

    fn collect_available(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, String> {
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
            pkg.key = crate::key::make(&BackendId::Flatpak, "", "", &application);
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

    fn collect_installed(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, String> {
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
            pkg.extra
                .push((EXTRA_APP_ID.into(), app.application.clone()));
            pkg.extra.push((EXTRA_BRANCH.into(), app.branch.clone()));
            pkg.extra
                .push((EXTRA_INSTALLATION.into(), app.installation.clone()));
            sink(pkg);
        }
        Ok(count)
    }

    fn collect_updates(&self, sink: &mut dyn FnMut(Package)) -> std::result::Result<usize, String> {
        let installed = self.installed_by_app()?;
        let mut packages = Vec::new();
        for (application, references) in self.refs_by_app(true)? {
            let Some(apps) = installed.get(&application) else {
                continue;
            };
            for app in apps {
                // A remote update ref belongs to one installed branch/arch.
                // Pairing every installed branch with the first remote ref
                // would invent phantom updates and duplicate cache keys.
                let Some(reference) = references.iter().find(|reference| {
                    reference.branch == app.branch
                        && (reference.arch.is_empty() || reference.arch == app.arch)
                        && !reference.origin.is_empty()
                        && reference.origin == app.origin
                }) else {
                    continue;
                };
                let from = app.version_or_branch();
                let mut pkg = make_package(
                    reference,
                    &app.installation,
                    Status::Upgrade { from: from.clone() },
                    false,
                );
                pkg.key = crate::key::make_flatpak(
                    &app.origin,
                    &app.installation,
                    &app.application,
                    &app.branch,
                    &app.arch,
                );
                pkg.repo = app.origin.clone();
                pkg.arch = app.arch.clone();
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
        .push((EXTRA_APP_ID.into(), reference.application.clone()));
    pkg.extra
        .push((EXTRA_BRANCH.into(), reference.branch.clone()));
    pkg.extra
        .push((EXTRA_INSTALLATION.into(), scope.to_string()));
    if installed {
        pkg.installed_version = Some(pkg.version.clone());
    }
    pkg
}

/// Render the cached fields of an installed Flatpak ref as an info card.
fn installed_flatpak_text(pkg: &Package) -> String {
    use std::fmt::Write as _;

    let mut text = String::new();
    let branch = pkg.branch().unwrap_or("");
    let installation = if pkg.scope.is_empty() {
        "system"
    } else {
        &pkg.scope
    };
    if let Some((name, _)) = pkg.description.split_once(" · ")
        && !name.is_empty()
        && name != pkg.name
    {
        let _ = writeln!(text, "Name            : {name}");
    }
    let _ = writeln!(text, "Application ID  : {}", pkg.name);
    if matches!(pkg.status, Status::Upgrade { .. }) {
        if let Some(installed) = &pkg.installed_version {
            let _ = writeln!(text, "Installed Version : {installed}");
        }
        let _ = writeln!(text, "Available Version : {}", pkg.version);
    } else {
        let _ = writeln!(text, "Version         : {}", pkg.version);
    }
    let _ = writeln!(text, "Origin          : {}", pkg.repo);
    let _ = writeln!(text, "Installation    : {installation}");
    if !branch.is_empty() {
        let _ = writeln!(text, "Branch          : {branch}");
        let _ = writeln!(
            text,
            "Ref             : {}/{}/{}",
            pkg.name, pkg.arch, branch
        );
    }
    text
}

impl Backend for Flatpak {
    fn id(&self) -> BackendId {
        BackendId::Flatpak
    }

    fn is_available(&self) -> bool {
        crate::util::command_exists(&self.cfg.flatpak_cmd)
    }

    fn list_available(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, BackendError> {
        self.collect_available(sink).map_err(BackendError::from)
    }

    fn list_installed(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, BackendError> {
        self.collect_installed(sink).map_err(BackendError::from)
    }

    fn list_updates(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, BackendError> {
        self.collect_updates(sink).map_err(BackendError::from)
    }

    fn preview(&self, package: &Package, installed: bool) -> Preview {
        if installed || matches!(package.status, Status::Upgrade { .. }) {
            return Preview::Text(installed_flatpak_text(package));
        }
        Preview::Command(CommandSpec {
            program: self.cfg.flatpak_cmd.clone(),
            args: vec!["search".to_string(), package.name.clone()],
        })
    }

    fn resolve_install_details(&self, packages: &mut [Package]) {
        for pkg in packages.iter_mut() {
            if pkg.backend != BackendId::Flatpak {
                continue;
            }
            let args = vec![
                "search".to_string(),
                "--columns=application,name,version,branch,remotes".to_string(),
                pkg.name.clone(),
            ];
            let Ok(output) = run_capture(&self.cfg.flatpak_cmd, &args) else {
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

    fn plans(
        &self,
        action: Action,
        packages: &[Package],
        all: bool,
        remove_deps: bool,
    ) -> std::result::Result<Vec<Plan>, BackendError> {
        self.collect_plans(action, packages, all, remove_deps)
            .map_err(BackendError::from)
    }
}
