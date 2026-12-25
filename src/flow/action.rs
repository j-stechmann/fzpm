// SPDX-License-Identifier: GPL-2.0-only

//! Action execution: plan rendering, confirmation, sudo, cache invalidation,
//! command execution and JSON action results.

use std::io::{self, IsTerminal, Write};
use std::process::{Command, Stdio};

use crate::backend::{Action, Plan};
use crate::cache;
use crate::error::{AppError, Result};
use crate::model::{BackendId, Package};
use crate::picker;
use crate::sudo;
use crate::util::{color_enabled, count_label, paint, render_argv};

use crate::updates::UpdateCacheNotice;

use super::App;
use super::report::{JsonCommand, JsonResult, cap};

/// Finish a command that had nothing to change, including in `--json` mode.
///
/// Every action termination path must emit exactly one JSON result so
/// automation never has to distinguish "no output" from a crash.
pub(super) fn finish_without_action(
    app: &App,
    action: Action,
    packages: &[Package],
    all: bool,
    message: &str,
) -> Result<i32> {
    app.out.essential(message);
    let mut result = JsonResult::for_action(action, packages, all);
    result.accepted = true;
    result.success = true;
    result.dry_run = app.opts.dry_run;
    result.message = Some(message.to_string());
    app.out.print_json(&result)?;
    Ok(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Selection {
    Selected,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RemovalMode {
    KeepDependencies,
    RemoveUnused,
}

/// One action request, with its selection and removal semantics made
/// explicit instead of hidden in boolean arguments.
pub(super) struct ActionRunner<'a> {
    app: &'a App,
    action: Action,
    selection: Selection,
    removal: RemovalMode,
    update_notice: Option<UpdateCacheNotice>,
}

impl<'a> ActionRunner<'a> {
    pub(super) fn new(app: &'a App, action: Action) -> Self {
        Self {
            app,
            action,
            selection: Selection::Selected,
            removal: RemovalMode::KeepDependencies,
            update_notice: None,
        }
    }

    pub(super) fn all(mut self) -> Self {
        self.selection = Selection::All;
        self
    }

    pub(super) fn with_update_notice(mut self, notice: UpdateCacheNotice) -> Self {
        self.update_notice = Some(notice);
        self
    }

    pub(super) fn removal(mut self, mode: RemovalMode) -> Self {
        self.removal = mode;
        self
    }

    pub(super) fn run(self, mut packages: Vec<Package>) -> Result<i32> {
        let all = self.selection == Selection::All;
        let remove_deps = self.removal == RemovalMode::RemoveUnused;
        if packages.is_empty() && !all {
            // The update picker reports an empty view through this path; keep
            // the message specific instead of adding a second "Nothing to do."
            let message = empty_packages_message(self.app, self.action);
            return finish_without_action(self.app, self.action, &packages, all, message);
        }
        prepare_packages(self.app, self.action, all, &mut packages);
        let plans = self
            .app
            .manager
            .plans(self.action, &packages, all, remove_deps)?;
        if plans.is_empty() {
            let message = if self.action == Action::Update && all {
                "No upgrade commands are needed for the enabled backends."
            } else {
                "No commands to run. Nothing to do."
            };
            return finish_without_action(self.app, self.action, &packages, all, message);
        }
        execute_action(
            self.app,
            self.action,
            all,
            &packages,
            &plans,
            self.update_notice,
            remove_deps,
        )
    }
}

fn empty_packages_message(app: &App, action: Action) -> &'static str {
    match action {
        Action::Update if app.manager.has(&BackendId::Flatpak) => {
            "No application updates available. Run `fzpm update --all` to apply Flatpak runtime updates."
        }
        Action::Update => "No updates available.",
        _ => "Nothing to do.",
    }
}

/// Enrich install rows and warn about a selective pacman/AUR upgrade.
fn prepare_packages(app: &App, action: Action, all: bool, packages: &mut [Package]) {
    // Update rows already carry the manager's old/new versions and source.
    // Re-querying `pacman -Si` for every one was the main reason an update with
    // many packages crawled before the confirmation summary. Installs still
    // resolve names in one batched call per backend.
    if action == Action::Install {
        crate::backend::resolve_install_details(&app.config, packages);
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
}

/// Describe, confirm, authenticate and execute the planned commands, then emit
/// the JSON result.
fn execute_action(
    app: &App,
    action: Action,
    all: bool,
    packages: &[Package],
    plans: &[Plan],
    update_notice: Option<UpdateCacheNotice>,
    remove_deps: bool,
) -> Result<i32> {
    describe_selection(app, action, packages, all, update_notice, remove_deps);
    if app.opts.dry_run {
        return finish_dry_run(app, action, packages, all, plans);
    }
    if !confirm(app, action)? {
        return finish_declined(app, action, packages, all);
    }

    if plans.iter().any(Plan::needs_credentials) && sudo::required(&app.config) {
        sudo::ensure_authenticated(&app.out, &app.config, "run these package manager commands")?;
    }

    // Invalidate before and after: a refresh overlapping the action must not be
    // treated as current, and an interrupted transaction must not leave the
    // cache claiming to be current.
    let _action = cache::ActionGuard::begin().map_err(|err| {
        AppError::new(format!(
            "could not mark the cache action in progress: {err}; refusing to run the package manager"
        ))
    })?;
    // Invalidate before running anything. If this fails, the package manager
    // must not run: its changes would be invisible to a cache that still looks
    // current.
    mark_cache_stale()?;
    let result = execute_all(app, plans);
    let post_invalidation = mark_cache_stale();
    let (records, mut success, mut failure_message) = match result {
        Ok(parts) => parts,
        Err(err) => {
            // Do not drop a post-action invalidation failure just because the
            // execution error is being propagated.
            if let Err(invalidation) = post_invalidation {
                return Err(AppError {
                    code: err.code,
                    message: format!(
                        "{}; additionally, the cache could not be marked stale: {invalidation}; run `fzpm cache refresh` before trusting cached data",
                        err.message
                    ),
                });
            }
            return Err(err);
        }
    };
    if let Err(err) = post_invalidation {
        success = false;
        // A refresh that overlaps the action can capture the pre-action
        // generation and write after the action marker is dropped. Without this
        // second bump, that snapshot can be treated as current even though its
        // data predates the action, so cached views and name resolution may be
        // stale until a refresh succeeds.
        let message = format!(
            "the package action ran, but the cache could not be marked stale: {err}. A cache snapshot written during or after the action may still be treated as current, so cached package and update views, installed-state checks, and name resolution may be stale until `fzpm cache refresh` succeeds"
        );
        failure_message = Some(match failure_message {
            Some(existing) => format!("{existing}; {message}"),
            None => message,
        });
    }

    if success {
        app.out
            .info(completion_message(action, all, packages.len()));
    } else if let Some(message) = &failure_message {
        app.out.error(message);
    }

    let exit_code = if success { 0 } else { 1 };
    let mut result = JsonResult::for_action(action, packages, all);
    result.accepted = true;
    result.success = success;
    result.commands = records;
    result.message = failure_message;
    result.exit_code = exit_code;
    app.out.print_json(&result)?;
    Ok(exit_code)
}
/// Print what the user selected and which operations it implies.
fn describe_selection(
    app: &App,
    action: Action,
    packages: &[Package],
    all: bool,
    update_notice: Option<UpdateCacheNotice>,
    remove_deps: bool,
) {
    let show_summary = confirmation_enabled(app);
    if show_summary {
        let heading = if !all {
            let verb = match action {
                Action::Install => "installed",
                Action::Update => "updated",
                Action::Remove => "removed",
            };
            format!(
                "The following {} will be {}:",
                count_label(packages.len(), "package", "packages"),
                verb
            )
        } else if packages.is_empty() {
            "Running a full upgrade so the package managers can refresh their metadata and apply anything new:".to_string()
        } else {
            format!(
                "Starting a full upgrade with the following {} currently cached as upgradable:",
                count_label(packages.len(), "available update", "available updates")
            )
        };
        app.out
            .essential(paint(color_enabled(), "1", heading.trim_end()));
    }
    if all && let Some(notice) = update_notice {
        if notice.unusable {
            app.out.warn(
                "The cached update list is unusable or incomplete; the full upgrade refreshes metadata itself.",
            );
        } else if notice.stale {
            app.out.warn(
                "The cached update list is stale because a package action changed the system since it was built; the full upgrade refreshes metadata itself.",
            );
        } else if notice.incomplete {
            app.out.warn(
                "The cached update list is incomplete because a backend failed or was not refreshed; the full upgrade refreshes metadata itself.",
            );
        } else if notice.metadata_stale {
            app.out.warn(
                "The cached update list may be out of date because a backend's metadata refresh was skipped or failed; the full upgrade refreshes metadata itself.",
            );
        }
    }
    if show_summary && !packages.is_empty() {
        app.out.essential(picker::selection_list(packages));
        app.out.essential("");
    }
    if action == Action::Remove && remove_deps {
        app.out.essential(
            "Dependencies that are no longer needed will be removed as well where the package manager and its configuration enable it; apt and dnf may also remove other automatically installed packages that are already unneeded. Pass --no-autoremove to remove only the selected packages.",
        );
        app.out.essential("");
    }
}

fn finish_dry_run(
    app: &App,
    action: Action,
    packages: &[Package],
    all: bool,
    plans: &[Plan],
) -> Result<i32> {
    let mut commands = Vec::new();
    for plan in plans {
        let argv = sudo::final_argv(&app.config, plan);
        let rendered = render_argv(&argv);
        app.out
            .essential(format!("==> {}\n$ {}", plan.label, rendered));
        commands.push(
            JsonCommand::new(plan.backend.as_str(), &plan.label, rendered, true, None).planned(),
        );
    }
    if !app.opts.json {
        app.out.info("Dry run: no commands were executed.");
    }
    let mut result = JsonResult::for_action(action, packages, all);
    result.accepted = true;
    result.success = true;
    result.dry_run = true;
    result.commands = commands;
    result.message = Some("dry run: no commands were executed".into());
    app.out.print_json(&result)?;
    Ok(0)
}

fn finish_declined(app: &App, action: Action, packages: &[Package], all: bool) -> Result<i32> {
    let message = match action {
        Action::Install => "Installation declined. Nothing was installed.",
        Action::Update => "Update declined. Nothing was changed.",
        Action::Remove => "Removal declined. Nothing was removed.",
    };
    app.out.essential(message);
    let mut result = JsonResult::for_action(action, packages, all);
    // A completed decline is a successful no-op for automation; `accepted`
    // carries the fact that the user said no.
    result.success = true;
    result.message = Some(message.to_string());
    app.out.print_json(&result)?;
    Ok(0)
}

/// Run plans in order, stopping at the first failure.
fn execute_all(app: &App, plans: &[Plan]) -> Result<(Vec<JsonCommand>, bool, Option<String>)> {
    let mut records = Vec::new();
    for plan in plans {
        let record = match execute_plan(app, plan) {
            Ok(record) => record,
            Err(err) => {
                // The plan may have started (or an earlier plan already ran)
                // even though its output could not be collected. Keep the
                // completed records in the JSON result; ActionRunner already
                // invalidated before execution and will again afterwards.
                let rendered = render_argv(&sudo::final_argv(&app.config, plan));
                records.push(
                    JsonCommand::new(plan.backend.as_str(), &plan.label, rendered, false, None)
                        .with_output(String::new(), err.to_string()),
                );
                return Ok((
                    records,
                    false,
                    Some(format!("{} command failed: {err}", plan.backend.label())),
                ));
            }
        };
        let success = record.success;
        let exit = record.exit_code;
        records.push(record);
        if !success {
            let status = exit
                .map(|code| format!(" (exit code {code})"))
                .unwrap_or_default();
            return Ok((
                records,
                false,
                Some(format!("{} command failed{status}", plan.backend.label())),
            ));
        }
    }
    Ok((records, true, None))
}

/// Any attempted plan may have changed what the package managers report. Bump
/// the generation so every cached mode is treated as stale; the next picker
/// still opens instantly from it, then replaces its list with the fresh
/// snapshot, while non-interactive commands rebuild it up front.
fn mark_cache_stale() -> Result<()> {
    cache::bump_generation()
        .map(|_| ())
        .map_err(|err| AppError::new(format!("could not mark the package cache stale: {err}")))
}

fn completion_message(action: Action, all: bool, package_count: usize) -> String {
    let packages = count_label(package_count, "package", "packages");
    match action {
        Action::Install => format!("Installation complete ({packages})."),
        Action::Update if all => "Full upgrade complete.".to_string(),
        Action::Update => format!("Update complete ({packages})."),
        Action::Remove => format!("Removal complete ({packages})."),
    }
}

/// Whether the interactive confirmation prompt (and its selection summary)
/// will be shown for this invocation.
fn confirmation_enabled(app: &App) -> bool {
    app.config.global.confirm && !app.opts.yes
}

fn confirm(app: &App, action: Action) -> Result<bool> {
    // Actions run straight through by default. `FZPM_CONFIRM` opts back
    // into the interactive prompt, which `--yes` can still skip.
    if !confirmation_enabled(app) {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        return Err(AppError::usage(format!(
            "refusing to {} without confirmation in a non-interactive session (stdin is not a terminal); pass --yes, or unset FZPM_CONFIRM (or set it to 0) to skip the prompt",
            action.verb()
        )));
    }
    let prompt = match action {
        Action::Install => "Proceed with installation? [y/N] ",
        Action::Update => "Proceed with update? [y/N] ",
        Action::Remove => "Proceed with removal? [y/N] ",
    };
    app.out.prompt(prompt);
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

fn execute_plan(app: &App, plan: &Plan) -> Result<JsonCommand> {
    let argv = sudo::final_argv(&app.config, plan);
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
        return Ok(JsonCommand::new(
            plan.backend.as_str(),
            &plan.label,
            rendered,
            success,
            exit_code,
        )
        .with_output(cap(&stdout), cap(&stderr)));
    }
    Ok(JsonCommand::new(
        plan.backend.as_str(),
        &plan.label,
        rendered,
        success,
        exit_code,
    ))
}
