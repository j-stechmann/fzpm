// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{BTreeMap, HashSet};
use std::io::{self, IsTerminal, Write};
use std::process::{Command, Stdio};

use serde::Serialize;

use crate::backend::{Action, Config, Manager, Plan, RefreshRequest};
use crate::cache::{self, Mode};
use crate::error::{AppError, Result};
use crate::model::{BackendId, Package, Status};
use crate::output::Out;
use crate::picker::{self, PickerOptions};
use crate::util::{format_timestamp, is_root, render_argv, run_capture, truncate};

#[derive(Clone, Debug)]
pub struct Options {
    pub yes: bool,
    pub dry_run: bool,
    pub json: bool,
    pub quiet: bool,
    pub no_refresh: bool,
    pub refresh_timeout: u64,
}

/// How much network work a cache rebuild may do on its own.
///
/// Automatic refreshes (background picker refresh, implicit cache builds) only
/// run rootless metadata queries. Explicit refreshes (`cache refresh`,
/// `--refresh`, and the empty/missing update case) may explain that some
/// backends need sudo and ask for it once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshPolicy {
    Automatic,
    Explicit,
}

pub struct App {
    pub manager: Manager,
    pub out: Out,
    pub opts: Options,
    pub config: Config,
}

impl App {
    pub fn new(config: Config, opts: Options) -> Self {
        let manager = Manager::detect(config.clone());
        let out = Out::new(opts.json, opts.quiet);
        Self {
            manager,
            out,
            opts,
            config,
        }
    }
}

#[derive(Debug, Serialize)]
struct JsonPackage {
    name: String,
    version: String,
    backend: String,
    repo: String,
    scope: String,
    status: String,
    installed_version: Option<String>,
    key: String,
}

impl From<&Package> for JsonPackage {
    fn from(pkg: &Package) -> Self {
        let status = match &pkg.status {
            Status::Available => "available".to_string(),
            Status::Installed => "installed".to_string(),
            Status::Upgrade { from } => format!("update:{from}"),
            Status::Marker => "all".to_string(),
        };
        Self {
            name: pkg.name.clone(),
            version: pkg.version.clone(),
            backend: pkg.backend.as_str().to_string(),
            repo: pkg.repo.clone(),
            scope: pkg.scope.clone(),
            status,
            installed_version: pkg.installed_version.clone(),
            key: pkg.key.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
struct JsonCommand {
    backend: String,
    label: String,
    command: String,
    success: bool,
    exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stdout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stderr: Option<String>,
}

#[derive(Debug, Serialize)]
struct JsonResult {
    command: String,
    accepted: bool,
    success: bool,
    dry_run: bool,
    all: bool,
    packages: Vec<JsonPackage>,
    commands: Vec<JsonCommand>,
    message: Option<String>,
    exit_code: i32,
}

pub fn install(app: &App, names: Vec<String>) -> Result<i32> {
    let action = Action::Install;
    let mode = Mode::Available;
    let packages = if names.is_empty() {
        match pick_packages(app, action, mode)? {
            Some(packages) => packages,
            None => return Ok(130),
        }
    } else {
        let resolved = resolve_names(app, action, mode, &names)?;
        if resolved.is_empty() {
            app.out.info("No matching packages found. Nothing to do.");
            return Ok(0);
        }
        resolved
    };
    run_action(app, action, mode, packages, false)
}

pub fn update(app: &App, names: Vec<String>, all_flag: bool) -> Result<i32> {
    let action = Action::Update;
    let mode = Mode::Updates;
    let all = all_flag || (names.len() == 1 && names[0] == "all");
    let names = if all { Vec::new() } else { names };

    if all {
        let force = !app.opts.no_refresh;
        let policy = refresh_policy_for(app, mode);
        let (packages, _) = load_updates(app, force, policy)?;
        return run_action(app, action, mode, packages, true);
    }

    if names.is_empty() {
        match pick_packages(app, action, mode)? {
            Some(packages) => {
                let all = packages.iter().any(|p| p.is_all_marker());
                if all {
                    let (updates, _) = load_updates(app, false, RefreshPolicy::Automatic)?;
                    return run_action(app, action, mode, updates, true);
                }
                run_action(app, action, mode, packages, false)
            }
            None => Ok(130),
        }
    } else {
        let resolved = resolve_names(app, action, mode, &names)?;
        if resolved.is_empty() {
            app.out.info("No matching updates found. Nothing to do.");
            return Ok(0);
        }
        run_action(app, action, mode, resolved, false)
    }
}

pub fn remove(app: &App, names: Vec<String>) -> Result<i32> {
    let action = Action::Remove;
    let mode = Mode::Installed;
    let packages = if names.is_empty() {
        match pick_packages(app, action, mode)? {
            Some(packages) => packages,
            None => return Ok(130),
        }
    } else {
        let resolved = resolve_names(app, action, mode, &names)?;
        if resolved.is_empty() {
            app.out.info("No matching installed packages found.");
            return Ok(0);
        }
        resolved
    };
    run_action(app, action, mode, packages, false)
}

/// True when the cache was just refreshed synchronously.
fn pick_packages(app: &App, action: Action, mode: Mode) -> Result<Option<Vec<Package>>> {
    let mut refreshed = false;
    let has_cache = cache::has_index(mode);
    let cached_len = if has_cache {
        cache::load_index(mode).len()
    } else {
        0
    };

    if !has_cache || (mode == Mode::Updates && cached_len == 0) {
        if app.opts.no_refresh {
            return Err(AppError::usage(format!(
                "no {} cache available and --no-refresh was given; run `fzpm cache refresh --mode {}` first",
                mode.name(),
                mode.name()
            )));
        }
        let policy = if mode == Mode::Updates {
            refresh_policy_for(app, mode)
        } else {
            RefreshPolicy::Automatic
        };
        refresh_and_cache(app, mode, policy)?;
        refreshed = true;
        let new_len = cache::load_index(mode).len();
        if new_len == 0 {
            match mode {
                Mode::Updates => {
                    app.out.info("No updates available.");
                    return Ok(Some(Vec::new()));
                }
                Mode::Installed => return Err(AppError::new("no installed packages were found")),
                Mode::Available => {
                    return Err(AppError::new(
                        "no packages were found; check your package manager backends",
                    ));
                }
            }
        }
    }

    let options = PickerOptions {
        mode,
        show_all: mode == Mode::Updates,
        refresh: !refreshed && !app.opts.no_refresh,
        refresh_timeout: app.opts.refresh_timeout,
    };
    let outcome = picker::pick(&app.manager, &options)?;
    for error in &outcome.errors {
        app.out.warn(error);
    }
    if options.refresh && !outcome.cache_written {
        app.out
            .warn("the cache refresh did not finish; the previous cache will be reused");
    }
    if outcome.cancelled {
        print_cancelled(app, action);
        return Ok(None);
    }
    if outcome.selected_keys.is_empty() && !outcome.all_selected {
        print_cancelled(app, action);
        return Ok(None);
    }
    if outcome.all_selected {
        return Ok(Some(vec![Package::all_marker()]));
    }

    let mut packages = Vec::new();
    let mut seen = HashSet::new();
    for key in &outcome.selected_keys {
        let pkg = outcome
            .packages
            .get(key)
            .cloned()
            .or_else(|| cache::lookup_in_mode(mode, key))
            .or_else(|| cache::lookup(key));
        match pkg {
            Some(pkg) => {
                if seen.insert(pkg.key.clone()) {
                    packages.push(pkg);
                }
            }
            None => app.out.warn(format!(
                "could not resolve selected package {key}; the cache may have been cleared"
            )),
        }
    }
    if packages.is_empty() && !outcome.selected_keys.is_empty() {
        return Err(AppError::new(
            "the selected packages could not be resolved from the cache",
        ));
    }
    Ok(Some(packages))
}

fn print_cancelled(app: &App, action: Action) {
    let message = match action {
        Action::Install => "Installation cancelled. Nothing was installed.",
        Action::Update => "Update cancelled. Nothing was changed.",
        Action::Remove => "Removal cancelled. Nothing was removed.",
    };
    app.out.info(message);
}

/// Load the full update list, optionally refreshing first.
fn load_updates(
    app: &App,
    force_refresh: bool,
    policy: RefreshPolicy,
) -> Result<(Vec<Package>, bool)> {
    let mut refreshed = false;
    let needs_refresh =
        force_refresh || !cache::has_index(Mode::Updates) || cache::is_stale(Mode::Updates);
    if needs_refresh {
        if app.opts.no_refresh && !cache::has_index(Mode::Updates) {
            return Err(AppError::usage(
                "no updates cache available and --no-refresh was given",
            ));
        }
        if !app.opts.no_refresh {
            refresh_and_cache(app, Mode::Updates, policy)?;
            refreshed = true;
        }
    }
    let mut packages = cache::load_packages(Mode::Updates);
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((packages, refreshed))
}

/// Choose whether an implicit rebuild should offer to escalate. The
/// empty/missing update cache is the one implicit case where we ask: without
/// the root-requiring data the command cannot answer the question it was
/// given. Other implicit rebuilds stay rootless.
fn refresh_policy_for(app: &App, mode: Mode) -> RefreshPolicy {
    if app.opts.no_refresh {
        return RefreshPolicy::Automatic;
    }
    let has_cache = cache::has_index(mode);
    let empty = !has_cache || cache::load_index(mode).is_empty();
    if mode == Mode::Updates && empty {
        RefreshPolicy::Explicit
    } else {
        RefreshPolicy::Automatic
    }
}

fn refresh_and_cache(app: &App, mode: Mode, policy: RefreshPolicy) -> Result<usize> {
    if app.manager.ids().is_empty() {
        return Err(AppError::new(
            "no supported package manager backends were found",
        ));
    }
    // Record the generation this refresh observed. If a successful action
    // bumps it while the refresh is in flight, the snapshot is stored as
    // stale instead of hiding the change.
    let generation = cache::generation();
    app.out.info(format!(
        "Building {} cache from {}…",
        mode.name(),
        app.manager.labels().join(", ")
    ));

    let requests = if app.opts.no_refresh {
        Vec::new()
    } else {
        app.manager.root_refreshes(mode)
    };
    let mut root_refreshed: Vec<String> = Vec::new();
    match policy {
        RefreshPolicy::Explicit => {
            run_root_refreshes(app, &requests, &mut root_refreshed);
        }
        RefreshPolicy::Automatic => {
            for request in &requests {
                app.out.warn(format!(
                    "{} metadata was not refreshed (requires sudo); run `fzpm cache refresh` to update it",
                    request.backend.label()
                ));
            }
        }
    }

    let mut result = app.manager.refresh_blocking(mode);
    for stat in &mut result.stats {
        if let Some(id) = BackendId::parse(&stat.backend)
            && let Some(note) = app.manager.metadata_note(&id, mode)
        {
            stat.note = Some(note);
        }
        if root_refreshed
            .iter()
            .any(|backend| backend == &stat.backend)
        {
            stat.note = Some(
                match stat.backend.as_str() {
                    "pacman" => "fresh via pacman -Sy (sudo)",
                    "apt" => "fresh via apt-get update (sudo)",
                    "dnf" => "fresh via dnf makecache --refresh (sudo)",
                    _ => "fresh via a privileged metadata refresh",
                }
                .to_string(),
            );
        }
        if requests
            .iter()
            .any(|request| request.backend.as_str() == stat.backend)
            && !root_refreshed
                .iter()
                .any(|backend| backend == &stat.backend)
        {
            let note = "metadata not refreshed (needs sudo or failed)";
            stat.note = Some(match stat.note.take() {
                Some(existing) => format!("{existing}; {note}"),
                None => note.to_string(),
            });
        }
    }
    for error in &result.errors {
        app.out.warn(error);
    }
    let count = cache::write_cache_at(mode, &result.packages, &result.stats, &generation)?;
    let total_ms: u64 = result.stats.iter().map(|s| s.duration_ms).sum();
    app.out.info(format!(
        "Cached {} package{} in {}ms ({}).",
        count,
        if count == 1 { "" } else { "s" },
        total_ms,
        mode.name()
    ));
    Ok(count)
}

/// Explain why an explicit refresh is about to ask for sudo, authenticate
/// once, and then run the privileged metadata refreshes.
fn run_root_refreshes(app: &App, requests: &[RefreshRequest], refreshed: &mut Vec<String>) {
    if requests.is_empty() {
        return;
    }
    let labels: Vec<&str> = requests
        .iter()
        .map(|request| request.backend.label())
        .collect();
    app.out.info(format!(
        "Refreshing {} metadata {} administrator privileges. Without sudo, fzpm can only use the metadata your system last refreshed, which may be out of date.",
        labels.join(", "),
        if labels.len() == 1 {
            "requires"
        } else {
            "require"
        }
    ));

    if app.opts.dry_run {
        for request in requests {
            let mut argv = request.argv.clone();
            if request.needs_root && !is_root() && !app.config.no_sudo {
                argv.insert(0, "sudo".into());
                argv.insert(1, "--".into());
            }
            app.out
                .info(format!("==> {}\n$ {}", request.label, render_argv(&argv)));
        }
        return;
    }

    let needs_sudo = requests
        .iter()
        .any(|request| request.needs_root && !is_root() && !app.config.no_sudo);
    if needs_sudo && !try_preauthorize_sudo(app) {
        app.out.warn(
            "skipping the privileged metadata refresh because sudo is unavailable (non-interactive session or authentication failed)",
        );
        return;
    }

    for request in requests {
        if request.needs_root && !is_root() && app.config.no_sudo {
            app.out.warn(format!(
                "skipping {} metadata refresh because sudo is disabled (FZPM_NO_SUDO)",
                request.backend.label()
            ));
            continue;
        }
        let use_sudo = request.needs_root && !is_root() && !app.config.no_sudo;
        match execute_refresh(app, request, use_sudo) {
            Ok(()) => refreshed.push(request.backend.as_str().to_string()),
            Err(err) => app.out.warn(format!("{}: {err}", request.backend.label())),
        }
    }
}

fn try_preauthorize_sudo(app: &App) -> bool {
    if is_root() {
        return true;
    }
    if app.config.no_sudo {
        return false;
    }
    let cached = Command::new("sudo")
        .args(["-n", "true"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if matches!(cached, Ok(status) if status.success()) {
        return true;
    }
    if !std::io::stdin().is_terminal() {
        return false;
    }
    app.out.info(
        "Administrator privileges are required to refresh package metadata; authenticating with sudo…",
    );
    matches!(
        Command::new("sudo").arg("-v").status(),
        Ok(status) if status.success()
    )
}

fn execute_refresh(
    app: &App,
    request: &RefreshRequest,
    use_sudo: bool,
) -> std::result::Result<(), String> {
    let mut argv = request.argv.clone();
    if use_sudo {
        argv.insert(0, "sudo".into());
        argv.insert(1, "--".into());
    }
    let rendered = render_argv(&argv);
    app.out
        .info(format!("==> {}\n$ {}", request.label, rendered));

    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]).stdin(Stdio::null());
    if app.opts.json {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let output = command
            .output()
            .map_err(|e| format!("failed to start {}: {e}", argv[0]))?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stdout.is_empty() {
            eprint!("{stdout}");
        }
        if !stderr.is_empty() {
            eprint!("{stderr}");
        }
        if !output.status.success() {
            return Err(format!("command failed ({})", output.status));
        }
    } else {
        let status = command
            .status()
            .map_err(|e| format!("failed to start {}: {e}", argv[0]))?;
        if !status.success() {
            return Err(format!("command failed ({status})"));
        }
    }
    Ok(())
}

fn resolve_names(app: &App, action: Action, mode: Mode, names: &[String]) -> Result<Vec<Package>> {
    let mut resolved = Vec::new();
    let mut unresolved: Vec<String> = Vec::new();
    let mut requested: Vec<(Option<BackendId>, String)> = Vec::new();
    for name in names {
        if let Some((prefix, rest)) = name.split_once(':')
            && let Some(backend) = BackendId::parse(prefix)
            && app.manager.has(&backend)
        {
            requested.push((Some(backend), rest.to_string()));
            continue;
        }
        requested.push((None, name.clone()));
    }

    let mut index = cache::load_index(mode);
    let mut already_refreshed = false;
    if (index.is_empty() || cache::is_stale(mode)) && !app.opts.no_refresh {
        let policy = if mode == Mode::Updates {
            refresh_policy_for(app, mode)
        } else {
            RefreshPolicy::Automatic
        };
        refresh_and_cache(app, mode, policy)?;
        index = cache::load_index(mode);
        already_refreshed = true;
    }

    for (backend_filter, name) in &requested {
        match best_match(app, mode, &index, name, backend_filter.clone()) {
            Some(pkg) => resolved.push(pkg),
            None => unresolved.push(name.clone()),
        }
    }

    if !unresolved.is_empty() && !app.opts.no_refresh && !already_refreshed {
        refresh_and_cache(app, mode, RefreshPolicy::Automatic)?;
        let index = cache::load_index(mode);
        let mut still_unresolved = Vec::new();
        for name in unresolved {
            let filter = requested
                .iter()
                .find(|(_, n)| n == &name)
                .and_then(|(b, _)| b.clone());
            match best_match(app, mode, &index, &name, filter) {
                Some(pkg) => resolved.push(pkg),
                None => still_unresolved.push(name),
            }
        }
        unresolved = still_unresolved;
    }

    for name in unresolved {
        let filter = requested
            .iter()
            .find(|(_, n)| n == &name)
            .and_then(|(b, _)| b.clone());
        let explicit_aur = matches!(filter, Some(BackendId::Aur));
        let backend = match filter {
            Some(id) => id,
            None => app
                .manager
                .primary_backend(&name)
                .ok_or_else(|| AppError::new(format!("no backend available to handle '{name}'")))?,
        };
        app.out.warn(format!(
            "'{}' is not in the {} cache; passing it directly to {}",
            name,
            mode.name(),
            backend
        ));
        let mut pkg = crate::backend::synthetic_package(backend, &name, action);
        if explicit_aur {
            // An explicit `aur:name` must force makepkg even when the AUR
            // entry is shadowed by a repository package.
            pkg.repo = "aur".to_string();
            pkg.key = format!("aur:aur::{}", name);
        }
        resolved.push(pkg);
    }

    resolved.sort_by(|a, b| a.name.cmp(&b.name));
    resolved.dedup_by(|a, b| a.name == b.name && a.backend == b.backend);
    Ok(resolved)
}

/// The package name embedded in a cache key.
///
/// Most keys are `backend:repo:scope:name`, but Flatpak installed/update keys
/// carry the branch and architecture after the app ID:
/// `flatpak:origin:installation:application:branch:arch`.
fn key_matches_name(key: &str, name: &str) -> bool {
    if key.rsplit(':').next() == Some(name) {
        return true;
    }
    key.starts_with("flatpak:") && key.split(':').nth(3) == Some(name)
}

fn best_match(
    app: &App,
    mode: Mode,
    index: &[cache::IndexEntry],
    name: &str,
    backend_filter: Option<BackendId>,
) -> Option<Package> {
    let _ = app;
    let mut candidates: Vec<Package> = Vec::new();
    for entry in index {
        if !key_matches_name(&entry.key, name) {
            continue;
        }
        let Some(pkg) = cache::lookup_in_mode(mode, &entry.key) else {
            continue;
        };
        if let Some(filter) = &backend_filter
            && &pkg.backend != filter
        {
            continue;
        }
        candidates.push(pkg);
    }
    // Only the backend is a decision here (a native manager before an AUR
    // helper); the package manager resolves repository/version at install time.
    candidates.sort_by(|a, b| {
        a.backend
            .priority()
            .cmp(&b.backend.priority())
            .then_with(|| a.repo.cmp(&b.repo))
    });
    candidates.into_iter().next()
}

fn run_action(
    app: &App,
    action: Action,
    mode: Mode,
    mut packages: Vec<Package>,
    all: bool,
) -> Result<i32> {
    if packages.is_empty() && !all {
        app.out.info("Nothing to do.");
        return Ok(0);
    }
    if action != Action::Remove {
        resolve_pacman_details(app, &mut packages);
        resolve_flatpak_details(app, &mut packages);
    }
    if action == Action::Update
        && !all
        && packages
            .iter()
            .any(|pkg| matches!(pkg.backend, BackendId::Pacman | BackendId::Aur))
    {
        app.out.warn(
            "selective upgrades leave a rolling-release system partially upgraded; selecting ALL is safer",
        );
    }
    let plans = app.manager.plans(action, &packages, all)?;

    if !all {
        let verb = match action {
            Action::Install => "installed",
            Action::Update => "updated",
            Action::Remove => "removed",
        };
        app.out.info(format!(
            "The following {} package{} will be {}:",
            packages.len(),
            if packages.len() == 1 { "" } else { "s" },
            verb
        ));
    } else if packages.is_empty() {
        app.out.info(
            "No cached updates; running a full upgrade so the package managers can refresh their metadata and apply anything new:",
        );
    } else {
        app.out.info(format!(
            "All {} available update{} will be applied:",
            packages.len(),
            if packages.len() == 1 { "" } else { "s" }
        ));
    }
    if !packages.is_empty() {
        app.out.info(picker::selection_table(&packages, action));
        app.out.info("");
    }

    if plans.is_empty() {
        app.out.info("No commands to run. Nothing to do.");
        return Ok(0);
    }

    if app.opts.dry_run {
        let mut commands = Vec::new();
        for plan in &plans {
            let argv = final_argv(app, plan);
            let rendered = render_argv(&argv);
            app.out.info(format!("==> {}\n$ {}", plan.label, rendered));
            commands.push(JsonCommand {
                backend: plan.backend.as_str().to_string(),
                label: plan.label.clone(),
                command: rendered,
                success: true,
                exit_code: None,
                stdout: None,
                stderr: None,
            });
        }
        let result = JsonResult {
            command: action.verb().to_string(),
            accepted: true,
            success: true,
            dry_run: true,
            all,
            packages: packages.iter().map(JsonPackage::from).collect(),
            commands,
            message: Some("dry run: no commands were executed".into()),
            exit_code: 0,
        };
        app.out.print_json(&result)?;
        return Ok(0);
    }

    if !confirm(app, action)? {
        let message = match action {
            Action::Install => "Installation declined. Nothing was installed.",
            Action::Update => "Update aborted. Nothing was changed.",
            Action::Remove => "Removal aborted. Nothing was removed.",
        };
        app.out.info(message);
        let result = JsonResult {
            command: action.verb().to_string(),
            accepted: false,
            success: false,
            dry_run: false,
            all,
            packages: packages.iter().map(JsonPackage::from).collect(),
            commands: Vec::new(),
            message: Some(message.to_string()),
            exit_code: 0,
        };
        app.out.print_json(&result)?;
        return Ok(0);
    }

    if plans
        .iter()
        .any(|plan| (plan.sudo || plan.needs_auth) && should_use_sudo(app, plan))
    {
        preauthorize_sudo(app)?;
    }

    let mut records = Vec::new();
    let mut success = true;
    let mut failure_message = None;
    for plan in &plans {
        let record = execute_plan(app, plan)?;
        let plan_ok = record.success;
        records.push(record);
        if !plan_ok {
            success = false;
            failure_message = Some(format!("{} command failed", plan.backend.label()));
            break;
        }
    }

    let exit_code = if success { 0 } else { 1 };
    // Any executed plan may have changed what the package managers report.
    // Bump the generation so every cached mode is treated as stale; the next
    // picker still opens instantly from it, then replaces its list with the
    // fresh snapshot, while non-interactive commands rebuild it up front.
    if !records.is_empty()
        && let Err(err) = cache::bump_generation()
    {
        app.out.warn(format!(
            "could not mark the package cache stale; the next run may show old data: {err}"
        ));
    }
    if success {
        let summary = match action {
            Action::Install => format!(
                "Installation complete ({} package{}).",
                packages.len(),
                if packages.len() == 1 { "" } else { "s" }
            ),
            Action::Update if all => "Full upgrade complete.".to_string(),
            Action::Update => format!(
                "Update complete ({} package{}).",
                packages.len(),
                if packages.len() == 1 { "" } else { "s" }
            ),
            Action::Remove => format!(
                "Removal complete ({} package{}).",
                packages.len(),
                if packages.len() == 1 { "" } else { "s" }
            ),
        };
        app.out.info(summary);
    } else if let Some(message) = &failure_message {
        app.out.error(message);
    }

    let result = JsonResult {
        command: action.verb().to_string(),
        accepted: true,
        success,
        dry_run: false,
        all,
        packages: packages.iter().map(JsonPackage::from).collect(),
        commands: records,
        message: failure_message,
        exit_code,
    };
    app.out.print_json(&result)?;
    let _ = mode;
    Ok(exit_code)
}

/// Ask pacman which package it would install for each selected name and update
/// the version/source shown in the confirmation table. This is a manager query,
/// not a local resolution.
fn resolve_pacman_details(app: &App, packages: &mut [Package]) {
    let dbpath = crate::backend::pacman::fresh_sync_db();
    for pkg in packages.iter_mut() {
        if pkg.backend != BackendId::Pacman || pkg.is_all_marker() {
            continue;
        }
        let is_update = matches!(pkg.status, Status::Upgrade { .. });
        // `-Si` reports the repository's stanza without running a transaction.
        // `-Sp` would fail here whenever the fresh scratch DB and the stale
        // local DB disagree about dependencies, which is exactly the update
        // scenario this table is for.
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

fn resolve_flatpak_details(app: &App, packages: &mut [Package]) {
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

fn should_use_sudo(app: &App, plan: &Plan) -> bool {
    !is_root() && !app.config.no_sudo && (plan.sudo || plan.needs_auth)
}

fn final_argv(app: &App, plan: &Plan) -> Vec<String> {
    if plan.sudo && !is_root() && !app.config.no_sudo {
        let mut argv = vec!["sudo".to_string()];
        let env_keys: Vec<String> = plan.env.iter().map(|(k, _)| k.clone()).collect();
        if !env_keys.is_empty() {
            argv.push(format!("--preserve-env={}", env_keys.join(",")));
        }
        argv.push("--".into());
        argv.extend(plan.argv.clone());
        argv
    } else {
        plan.argv.clone()
    }
}

fn confirm(app: &App, action: Action) -> Result<bool> {
    if app.opts.yes {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        return Err(AppError::usage(format!(
            "refusing to {} without confirmation in a non-interactive session (stdin is not a terminal); pass --yes to automate",
            action.verb()
        )));
    }
    let prompt = match action {
        Action::Install => "Proceed with installation? [y/N] ",
        Action::Update => "Proceed with update? [y/N] ",
        Action::Remove => "Proceed with removal? [y/N] ",
    };
    if app.opts.json {
        eprint!("{prompt}");
    } else {
        print!("{prompt}");
    }
    io::stdout().flush().ok();
    io::stderr().flush().ok();
    let mut line = String::new();
    let read = io::stdin().read_line(&mut line)?;
    if read == 0 {
        return Ok(false);
    }
    let answer = line.trim().to_ascii_lowercase();
    Ok(matches!(answer.as_str(), "y" | "yes"))
}

fn preauthorize_sudo(app: &App) -> Result<()> {
    if is_root() || app.config.no_sudo {
        return Ok(());
    }
    // Already authenticated (or NOPASSWD)?
    let cached = Command::new("sudo")
        .args(["-n", "true"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if matches!(cached, Ok(status) if status.success()) {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        return Err(AppError::new(
            "sudo requires a password but stdin is not a terminal; run as root or configure passwordless sudo",
        ));
    }
    app.out
        .info("Administrator privileges are required; authenticating with sudo…");
    let status = Command::new("sudo")
        .arg("-v")
        .status()
        .map_err(|e| AppError::new(format!("failed to run sudo: {e}")))?;
    if !status.success() {
        return Err(AppError::new("sudo authentication failed"));
    }
    Ok(())
}

fn execute_plan(app: &App, plan: &Plan) -> Result<JsonCommand> {
    let argv = final_argv(app, plan);
    let rendered = render_argv(&argv);
    app.out.info(format!("==> {}\n$ {}", plan.label, rendered));

    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]);
    for (key, value) in &plan.env {
        command.env(key, value);
    }
    if app.opts.json {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
    } else {
        command.stdout(Stdio::inherit()).stderr(Stdio::inherit());
    }
    command.stdin(Stdio::null());

    let output = command
        .output()
        .map_err(|e| AppError::new(format!("failed to start {}: {e}", argv[0])))?;

    let success = output.status.success();
    let exit_code = output.status.code();
    if app.opts.json {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stdout.is_empty() {
            eprint!("{stdout}");
        }
        if !stderr.is_empty() {
            eprint!("{stderr}");
        }
        return Ok(JsonCommand {
            backend: plan.backend.as_str().to_string(),
            label: plan.label.clone(),
            command: rendered,
            success,
            exit_code,
            stdout: Some(cap(&stdout)),
            stderr: Some(cap(&stderr)),
        });
    }
    Ok(JsonCommand {
        backend: plan.backend.as_str().to_string(),
        label: plan.label.clone(),
        command: rendered,
        success,
        exit_code,
        stdout: None,
        stderr: None,
    })
}

fn cap(value: &str) -> String {
    const LIMIT: usize = 32 * 1024;
    if value.len() <= LIMIT {
        value.to_string()
    } else {
        format!(
            "{}\n… ({} bytes truncated)",
            truncate(value, LIMIT),
            value.len() - LIMIT
        )
    }
}

// ---------------------------------------------------------------------------
// Non-interactive commands: list / search / cache
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    Available,
    Installed,
    Updates,
}

impl ListKind {
    pub fn mode(&self) -> Mode {
        match self {
            ListKind::Available => Mode::Available,
            ListKind::Installed => Mode::Installed,
            ListKind::Updates => Mode::Updates,
        }
    }
}

pub fn list(app: &App, kind: ListKind, refresh: bool, limit: Option<usize>) -> Result<i32> {
    let mode = kind.mode();
    if refresh || !cache::has_index(mode) || cache::is_stale(mode) {
        if app.opts.no_refresh && !cache::has_index(mode) {
            return Err(AppError::usage(
                "no cache available and --no-refresh was given",
            ));
        }
        if !app.opts.no_refresh {
            let policy = if refresh {
                RefreshPolicy::Explicit
            } else {
                RefreshPolicy::Automatic
            };
            refresh_and_cache(app, mode, policy)?;
        }
    }
    let mut packages = cache::load_packages(mode);
    packages.sort_by_key(|a| a.name.to_lowercase());
    if let Some(limit) = limit {
        packages.truncate(limit);
    }
    if app.opts.json {
        let json: Vec<JsonPackage> = packages.iter().map(JsonPackage::from).collect();
        app.out.print_json(&json)?;
    } else {
        for pkg in &packages {
            crate::outln!("{}", pkg.display());
        }
        if !app.opts.quiet {
            eprintln!(
                "{} package{}",
                packages.len(),
                if packages.len() == 1 { "" } else { "s" }
            );
        }
    }
    Ok(0)
}

pub fn search(
    app: &App,
    query: &str,
    kind: ListKind,
    refresh: bool,
    limit: Option<usize>,
) -> Result<i32> {
    let mode = kind.mode();
    if refresh || !cache::has_index(mode) || cache::is_stale(mode) {
        if app.opts.no_refresh && !cache::has_index(mode) {
            return Err(AppError::usage(
                "no cache available and --no-refresh was given",
            ));
        }
        if !app.opts.no_refresh {
            let policy = if refresh {
                RefreshPolicy::Explicit
            } else {
                RefreshPolicy::Automatic
            };
            refresh_and_cache(app, mode, policy)?;
        }
    }
    // Matching is intentionally name-only: descriptions and repositories are
    // display data, not search keys. This mirrors the interactive picker.
    let needle = query.to_lowercase();
    let mut matches: Vec<(Package, String)> = cache::load_packages(mode)
        .into_iter()
        .filter_map(|p| {
            let name = p.name.to_lowercase();
            if name.contains(&needle) {
                Some((p, name))
            } else {
                None
            }
        })
        .collect();
    matches.sort_by(|(a, a_name), (b, b_name)| {
        let a_exact = a_name == &needle;
        let b_exact = b_name == &needle;
        let a_prefix = a_name.starts_with(&needle);
        let b_prefix = b_name.starts_with(&needle);
        b_exact
            .cmp(&a_exact)
            .then_with(|| b_prefix.cmp(&a_prefix))
            .then_with(|| a_name.cmp(b_name))
            .then_with(|| a.backend.cmp(&b.backend))
            .then_with(|| a.repo.cmp(&b.repo))
    });
    let mut packages: Vec<Package> = matches.into_iter().map(|(pkg, _)| pkg).collect();
    if let Some(limit) = limit {
        packages.truncate(limit);
    }
    if app.opts.json {
        let json: Vec<JsonPackage> = packages.iter().map(JsonPackage::from).collect();
        app.out.print_json(&json)?;
    } else {
        for pkg in &packages {
            crate::outln!("{}", pkg.display());
        }
        if !app.opts.quiet {
            eprintln!(
                "{} result{}",
                packages.len(),
                if packages.len() == 1 { "" } else { "s" }
            );
        }
    }
    if packages.is_empty() {
        return Ok(1);
    }
    Ok(0)
}

pub fn cache_refresh(app: &App, modes: &[Mode], backends: &[String]) -> Result<i32> {
    let _ = backends;
    let mut summary: BTreeMap<String, usize> = BTreeMap::new();
    let mut total = 0usize;
    for mode in modes {
        let count = refresh_and_cache(app, *mode, RefreshPolicy::Explicit)?;
        summary.insert(mode.name().to_string(), count);
        total += count;
    }
    if app.opts.json {
        #[derive(Serialize)]
        struct CacheSummary {
            modes: BTreeMap<String, usize>,
            total: usize,
        }
        app.out.print_json(&CacheSummary {
            modes: summary,
            total,
        })?;
    }
    Ok(0)
}

pub fn cache_info(app: &App) -> Result<i32> {
    #[derive(Serialize)]
    struct ModeInfo {
        mode: String,
        count: usize,
        updated_at: Option<i64>,
        updated: Option<String>,
        age_seconds: Option<i64>,
        stale: bool,
        backends: Vec<crate::model::BackendStat>,
    }
    let mut infos = Vec::new();
    for mode in Mode::all() {
        let meta = cache::load_meta(mode);
        infos.push(ModeInfo {
            mode: mode.name().to_string(),
            count: meta.as_ref().map(|m| m.count).unwrap_or(0),
            updated_at: meta.as_ref().map(|m| m.updated_at),
            updated: meta.as_ref().map(|m| format_timestamp(m.updated_at)),
            age_seconds: cache::cache_age_seconds(mode),
            stale: cache::is_stale(mode),
            backends: meta.map(|m| m.backends).unwrap_or_default(),
        });
    }
    if app.opts.json {
        app.out.print_json(&infos)?;
    } else {
        crate::outln!("fzpm cache: {}", cache::root().display());
        for info in &infos {
            let age = match info.age_seconds {
                Some(seconds) => format!("{}s ago", seconds),
                None => "never".to_string(),
            };
            let stale = if info.stale { "  [stale]" } else { "" };
            crate::outln!(
                "  {:<10} {:>8} packages   updated {:<24} ({}){}",
                info.mode,
                info.count,
                info.updated.clone().unwrap_or_else(|| "-".into()),
                age,
                stale
            );
            for backend in &info.backends {
                let status = match &backend.error {
                    Some(err) => format!("error: {}", truncate(err, 80)),
                    None => format!("{} packages", backend.count),
                };
                let note = backend
                    .note
                    .as_ref()
                    .map(|note| format!(" — {note}"))
                    .unwrap_or_default();
                crate::outln!(
                    "      {:<10} {} ({} ms){}",
                    backend.backend,
                    status,
                    backend.duration_ms,
                    note
                );
            }
        }
    }
    Ok(0)
}

pub fn cache_clear(app: &App) -> Result<i32> {
    cache::clear()?;
    app.out.info("Cache cleared.");
    Ok(0)
}

pub fn cache_root_path() -> String {
    cache::root().display().to_string()
}
