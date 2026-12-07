// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{BTreeMap, HashMap, HashSet};

use super::{Action, Backend, BackendError, CommandSpec, FlatpakConfig, Plan, Preview};
use crate::model::{BackendId, EXTRA_APP_ID, EXTRA_BRANCH, EXTRA_INSTALLATION, Package, Status};
use crate::util::run_capture;

pub struct Flatpak {
    cfg: FlatpakConfig,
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
        crate::key::make_flatpak(
            &self.origin,
            &self.installation,
            &self.application,
            &self.branch,
            &self.arch,
        )
    }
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

const INSTALLED_COLUMNS: &str = "application,name,version,origin,installation,branch,arch";
const AVAILABLE_COLUMNS: &str = "application,name,version,origin,branch,arch";

/// Whether the first line is a header whose field order differs from the one we
/// requested. A compatibility implementation that ignores `--columns` would
/// otherwise shift every value into the wrong field.
fn normalize_header_field(field: &str) -> String {
    let field = field.trim().to_ascii_lowercase();
    if field == "application id" {
        "application".to_string()
    } else {
        field
    }
}

fn unexpected_header(output: &str, expected: &str) -> bool {
    let Some(line) = output.lines().find(|line| !line.trim().is_empty()) else {
        return false;
    };
    let lower: Vec<String> = line.split('\t').map(normalize_header_field).collect();
    let known = [
        "application",
        "application id",
        "name",
        "version",
        "origin",
        "installation",
        "branch",
        "arch",
    ];
    if lower
        .iter()
        .filter(|field| known.contains(&field.as_str()))
        .count()
        < 2
    {
        return false;
    }
    lower.join(",") != expected
}

fn expected_header(fields: &[&str], expected: &str) -> bool {
    fields
        .iter()
        .map(|field| normalize_header_field(field))
        .collect::<Vec<_>>()
        .join(",")
        == expected
}

/// Number of non-empty lines that are data rather than the expected header.
fn data_line_count(output: &str, expected: &str) -> usize {
    output
        .lines()
        .filter(|line| {
            if line.trim().is_empty() {
                return false;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            !expected_header(&fields, expected)
        })
        .count()
}

/// Parse `flatpak list --app --columns=...` output.
pub fn parse_installed_apps(output: &str) -> Vec<InstalledApp> {
    let mut apps = Vec::new();
    for line in output.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 7 || f[0].is_empty() || expected_header(&f, INSTALLED_COLUMNS) {
            continue;
        }
        apps.push(InstalledApp {
            application: f[0].to_string(),
            name: f[1].to_string(),
            version: f[2].to_string(),
            origin: f[3].to_string(),
            installation: f[4].to_string(),
            branch: f[5].to_string(),
            arch: f[6].to_string(),
        });
    }
    apps
}

pub fn parse_installed_apps_json(output: &str) -> std::result::Result<Vec<InstalledApp>, String> {
    let value: serde_json::Value = serde_json::from_str(output)
        .map_err(|err| format!("flatpak list --json returned invalid JSON: {err}"))?;
    let rows = value
        .as_array()
        .ok_or_else(|| "flatpak list --json did not return an array".to_string())?;
    let field = |row: &serde_json::Value, names: &[&str]| {
        names
            .iter()
            .find_map(|name| row.get(*name).and_then(serde_json::Value::as_str))
            .unwrap_or("")
            .to_string()
    };
    let mut apps = Vec::new();
    for row in rows {
        let application = field(row, &["application", "application_id"]);
        if !plausible_application(&application) {
            return Err(
                "flatpak list --json did not identify a plausible application id; cannot read installed applications"
                    .to_string(),
            );
        }
        let installation = field(row, &["installation", "installation_id"]);
        let branch = field(row, &["branch"]);
        let arch = field(row, &["arch"]);
        if installation.is_empty() || branch.is_empty() || !plausible_arch(&arch) {
            return Err(
                "flatpak list --json did not identify the installed ref (installation/branch/arch); cannot read installed applications"
                    .to_string(),
            );
        }
        apps.push(InstalledApp {
            application,
            name: field(row, &["name"]),
            version: field(row, &["version"]),
            origin: field(row, &["origin"]),
            installation,
            branch,
            arch,
        });
    }
    Ok(apps)
}

/// Unique scopes from a clean single-column `flatpak list` response.
fn single_column_scopes(output: &str) -> Vec<String> {
    let mut scopes = Vec::new();
    for line in output.lines() {
        let scope = line.trim();
        // A single-column response contains installation names only. Flatpak
        // prints a non-default system installation as `system (<id>)`; that
        // display string is valid here even though it contains a space. Any
        // other whitespace-separated line is a full compatibility row, so let
        // the JSON fallback identify the scope by field name instead.
        let single_column = !scope.chars().any(char::is_whitespace) || is_system_display(scope);
        if !scope.is_empty()
            && single_column
            && !scope.eq_ignore_ascii_case("installation")
            && !scopes.iter().any(|known| known == scope)
        {
            scopes.push(scope.to_string());
        }
    }
    scopes
}

/// Whether every non-empty line is either a header or one recognizable
/// single-column installation name. A line such as `named install` means the
/// response is a different layout, so returning the scopes parsed so far would
/// silently drop a named installation.
fn single_column_output_is_clean(output: &str) -> bool {
    output.lines().all(|line| {
        let line = line.trim();
        line.is_empty()
            || line.eq_ignore_ascii_case("installation")
            || !line.chars().any(char::is_whitespace)
            || is_system_display(line)
    })
}

fn plausible_application(value: &str) -> bool {
    value.contains('.') && !value.chars().any(char::is_whitespace)
}

/// Whether `scope` is Flatpak's display name for a non-default system
/// installation (`system (<id>)`).
fn is_system_display(scope: &str) -> bool {
    scope
        .strip_prefix("system (")
        .and_then(|rest| rest.strip_suffix(')'))
        .is_some_and(|id| !id.trim().is_empty())
}

/// The installation identifier accepted by `flatpak --installation=NAME`.
fn installation_id(scope: &str) -> &str {
    scope
        .strip_prefix("system (")
        .and_then(|rest| rest.strip_suffix(')'))
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or(scope)
}

/// Installation scopes from `flatpak list --json`.
///
/// `None` means the JSON rows exist but do not name an installation, as with a
/// scoped `flatpak list --user`. Callers then check the explicit scopes rather
/// than guessing from a text column.
pub fn installation_scopes_from_json(
    output: &str,
) -> std::result::Result<Option<Vec<String>>, String> {
    let value: serde_json::Value = serde_json::from_str(output)
        .map_err(|err| format!("flatpak list --json returned invalid JSON: {err}"))?;
    let rows = value
        .as_array()
        .ok_or_else(|| "flatpak list --json did not return an array".to_string())?;
    if rows.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let mut scopes = Vec::new();
    let mut missing = false;
    for row in rows {
        match row
            .get("installation")
            .or_else(|| row.get("installation_id"))
            .and_then(serde_json::Value::as_str)
        {
            Some(scope) if !scope.trim().is_empty() => {
                let scope = scope.trim();
                if !scopes.iter().any(|known| known == scope) {
                    scopes.push(scope.to_string());
                }
            }
            _ => missing = true,
        }
    }
    if missing { Ok(None) } else { Ok(Some(scopes)) }
}

/// Parse `flatpak remote-ls --app --columns=...` output.
pub fn parse_available_refs(output: &str) -> Vec<AvailableRef> {
    let mut refs = Vec::new();
    for line in output.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 6 || f[0].is_empty() || expected_header(&f, AVAILABLE_COLUMNS) {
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

fn looks_like_ref(reference: &AvailableRef) -> bool {
    plausible_application(&reference.application)
        && !reference.origin.is_empty()
        && !reference.branch.is_empty()
        && plausible_arch(&reference.arch)
}

/// Flatpak ships on many architectures and new ones appear over time, so
/// validate the shape (no whitespace/header, usually containing a digit)
/// rather than a fixed allowlist. The default text layout puts the origin in
/// the architecture position, and origins like `flathub` fail this check.
fn plausible_arch(arch: &str) -> bool {
    !arch.is_empty()
        && (arch == "arm" || arch.chars().any(|ch| ch.is_ascii_digit()))
        && !arch.chars().any(char::is_whitespace)
        && !matches!(
            arch.to_ascii_lowercase().as_str(),
            "application"
                | "application id"
                | "name"
                | "version"
                | "origin"
                | "installation"
                | "branch"
                | "arch"
        )
}

pub fn parse_available_refs_json(output: &str) -> std::result::Result<Vec<AvailableRef>, String> {
    let value: serde_json::Value = serde_json::from_str(output)
        .map_err(|err| format!("flatpak remote-ls --json returned invalid JSON: {err}"))?;
    let rows = value
        .as_array()
        .ok_or_else(|| "flatpak remote-ls --json did not return an array".to_string())?;
    let field = |row: &serde_json::Value, names: &[&str]| {
        names
            .iter()
            .find_map(|name| row.get(*name).and_then(serde_json::Value::as_str))
            .unwrap_or("")
            .to_string()
    };
    let mut refs = Vec::new();
    for row in rows {
        let application = field(row, &["application", "application_id"]);
        let origin = field(row, &["origin"]);
        let branch = field(row, &["branch"]);
        let arch = field(row, &["arch"]);
        if !plausible_application(&application)
            || origin.is_empty()
            || branch.is_empty()
            || !plausible_arch(&arch)
        {
            return Err(
                "flatpak remote-ls --json did not identify a plausible ref (application/origin/branch/arch); cannot read available applications"
                    .to_string(),
            );
        }
        refs.push(AvailableRef {
            application,
            name: field(row, &["name"]),
            version: field(row, &["version"]),
            origin,
            branch,
            arch,
        });
    }
    Ok(refs)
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

impl Flatpak {
    fn collect_plans(
        &self,
        action: Action,
        packages: &[Package],
        all: bool,
        remove_deps: bool,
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

        let mut plans = Vec::new();
        let mut cleanup_plans = Vec::new();
        for (scope, mut names) in groups {
            names.sort();
            names.dedup();
            let installation = installation_id(&scope);
            let scope_flag = if installation.is_empty() {
                // An available row does not identify an installation. Let
                // Flatpak choose its configured default rather than inventing
                // a system scope.
                String::new()
            } else if installation == "user" {
                "--user".to_string()
            } else if installation == "system" {
                "--system".to_string()
            } else {
                // `--installation=NAME` takes the installation id, not the
                // `system (<id>)` display string from `flatpak list`.
                format!("--installation={installation}")
            };
            let scope_label = if scope.is_empty() {
                "default installation".to_string()
            } else {
                scope.clone()
            };
            let (label, argv) = match action {
                Action::Install => {
                    // Preserve origins where known; flatpak accepts a remote
                    // only when it is followed by refs.
                    let origins: HashSet<&str> = packages
                        .iter()
                        .filter(|pkg| pkg.scope == scope && !pkg.scope.is_empty())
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
                            "{} ({scope_label})",
                            super::plan_label("flatpak", "install", names.len(), "app", "apps")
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
                    argv.extend(names.clone());
                    (
                        format!(
                            "{} ({scope_label})",
                            super::plan_label("flatpak", "update", names.len(), "app", "apps")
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
                            "{} ({scope_label})",
                            super::plan_label("flatpak", "remove", names.len(), "app", "apps")
                        ),
                        argv,
                    )
                }
            };
            let mut argv = argv;
            argv.retain(|arg| !arg.is_empty());
            let mut plan = Plan::new(BackendId::Flatpak, label, argv);
            // Flatpak only has one user installation; every known non-user
            // scope, including a named non-default installation, is
            // system-wide. An unknown install scope is left to Flatpak.
            let needs_root = !scope.is_empty() && scope != "user";
            if needs_root {
                plan = plan.requiring_root();
            }
            plans.push(plan);
            if action == Action::Remove && remove_deps {
                // Removing an application can leave runtimes with no other
                // users in that installation. Cleanup is a separate flatpak
                // invocation because `uninstall --unused` accepts no app refs.
                // Defer cleanup until every selected removal has run: a cleanup
                // failure must not leave another selected application installed.
                let mut argv = vec![
                    cmd.clone(),
                    "uninstall".into(),
                    "-y".into(),
                    "--noninteractive".into(),
                    scope_flag.clone(),
                    "--unused".into(),
                ];
                argv.retain(|arg| !arg.is_empty());
                let mut cleanup = Plan::new(
                    BackendId::Flatpak,
                    format!("flatpak — remove unused runtimes ({scope_label})"),
                    argv,
                );
                if needs_root {
                    cleanup = cleanup.requiring_root();
                }
                cleanup_plans.push(cleanup);
            }
        }
        plans.extend(cleanup_plans);
        Ok(plans)
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_column_scopes_ignore_headers_and_duplicates() {
        assert_eq!(
            single_column_scopes("installation\nsystem\nuser\nuser\n"),
            vec!["system".to_string(), "user".to_string()]
        );
        assert!(single_column_scopes("system\torg.example.App\n").is_empty());
        assert!(
            single_column_scopes("System org.example.App 1.0 stable flathub system\n").is_empty()
        );
        assert_eq!(
            single_column_scopes("custom-installation\n"),
            vec!["custom-installation".to_string()]
        );
        assert_eq!(
            single_column_scopes("system\nsystem (custom)\n"),
            vec!["system".to_string(), "system (custom)".to_string()]
        );
        assert_eq!(installation_id("system (custom)"), "custom");
        assert_eq!(installation_id("system"), "system");
        assert_eq!(installation_id("custom"), "custom");
    }

    #[test]
    fn json_scopes_follow_field_names_not_column_positions() {
        let both = r#"[
            {"name":"Example","application_id":"org.example.App","branch":"stable","arch":"x86_64","origin":"flathub","installation":"system"},
            {"name":"Platform","application_id":"org.freedesktop.Platform","branch":"stable","arch":"x86_64","origin":"flathub","installation":"user"}
        ]"#;
        assert_eq!(
            installation_scopes_from_json(both).unwrap(),
            Some(vec!["system".to_string(), "user".to_string()])
        );

        // A scoped listing omits the installation field entirely.
        let scoped =
            r#"[{"name":"Mesa","application_id":"org.freedesktop.Platform","branch":"25.08"}]"#;
        assert_eq!(installation_scopes_from_json(scoped).unwrap(), None);
        assert_eq!(
            installation_scopes_from_json("[]").unwrap(),
            Some(Vec::new())
        );
    }

    #[test]
    fn partial_single_column_scope_output_is_not_accepted() {
        assert!(single_column_output_is_clean(
            "installation\nsystem\nsystem (custom)\n"
        ));
        assert!(!single_column_output_is_clean("system\nnamed install\n"));
    }

    #[test]
    fn text_headers_are_skipped_and_reordered_headers_are_detected() {
        let expected = "Application\tName\tVersion\tOrigin\tInstallation\tBranch\tArch\norg.example.App\tExample\t1.0\tflathub\tsystem\tstable\tx86_64\n";
        let apps = parse_installed_apps(expected);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].application, "org.example.App");

        let reordered = "Name\tApplication ID\tVersion\tBranch\tArch\tOrigin\tInstallation\n";
        assert!(unexpected_header(reordered, INSTALLED_COLUMNS));
        assert!(!unexpected_header(expected, INSTALLED_COLUMNS));
        let origin_named_app = "org.example.App\tOrigin\t1.0\tflathub\tsystem\tstable\tx86_64\n";
        assert!(!unexpected_header(origin_named_app, INSTALLED_COLUMNS));
        let canonical = "Application ID\tName\tVersion\tOrigin\tInstallation\tBranch\tArch\n";
        assert!(!unexpected_header(canonical, INSTALLED_COLUMNS));
        assert_eq!(data_line_count(canonical, INSTALLED_COLUMNS), 0);

        let json = r#"[{"application_id":"org.example.App","name":"Example","version":"1.0","origin":"flathub","installation":"user","branch":"stable","arch":"x86_64"}]"#;
        let apps = parse_installed_apps_json(json).unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].installation, "user");
    }

    #[test]
    fn available_json_uses_field_names() {
        let json = r#"[{"application_id":"org.example.App","name":"Example","version":"1.0","origin":"flathub","branch":"stable","arch":"x86_64"}]"#;
        let refs = parse_available_refs_json(json).unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].application, "org.example.App");
        assert_eq!(refs[0].origin, "flathub");
    }

    #[test]
    fn json_rejects_implausible_application_ids() {
        let installed = r#"[{"application_id":"--all","installation":"user","branch":"stable","arch":"x86_64"}]"#;
        assert!(parse_installed_apps_json(installed).is_err());
        let available =
            r#"[{"application_id":"--all","origin":"flathub","branch":"stable","arch":"x86_64"}]"#;
        assert!(parse_available_refs_json(available).is_err());
    }

    #[test]
    fn unknown_json_schemas_are_not_an_empty_list() {
        let unknown = r#"[{"name":"Example","branch":"stable"}]"#;
        assert!(parse_installed_apps_json(unknown).is_err());
        assert!(parse_available_refs_json(unknown).is_err());
        assert!(parse_installed_apps_json("[]").unwrap().is_empty());
        assert!(parse_available_refs_json("[]").unwrap().is_empty());
    }

    #[test]
    fn header_only_text_is_an_empty_list() {
        assert_eq!(
            data_line_count(
                "Application\tName\tVersion\tOrigin\tInstallation\tBranch\tArch\n",
                INSTALLED_COLUMNS
            ),
            0
        );
        assert_eq!(
            data_line_count(
                "Application\tName\tVersion\tOrigin\tBranch\tArch\n",
                AVAILABLE_COLUMNS
            ),
            0
        );
        assert_eq!(
            data_line_count(
                "org.example.App\tExample\t1.0\tflathub\tuser\tstable\tx86_64\n",
                INSTALLED_COLUMNS
            ),
            1
        );
    }

    #[test]
    fn architecture_validation_is_shape_based() {
        assert!(plausible_arch("x86_64"));
        assert!(plausible_arch("ppc64el"));
        assert!(plausible_arch("s390x"));
        assert!(plausible_arch("loong64"));
        assert!(plausible_arch("arm"));
        assert!(!plausible_arch("flathub"));
        assert!(!plausible_arch("stable"));
    }

    #[test]
    fn json_scopes_reject_malformed_output() {
        assert!(installation_scopes_from_json("not json").is_err());
        assert!(installation_scopes_from_json("{}").is_err());
    }
}
