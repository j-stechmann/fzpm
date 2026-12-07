// SPDX-License-Identifier: GPL-2.0-only

//! Cache rebuild orchestration, including the sudo policy for root-requiring
//! metadata refreshes.

use std::collections::HashSet;
use std::process::{Command, Stdio};
use std::time::Instant;

use crate::backend::{RefreshRequest, RefreshResult};
use crate::cache::{self, Mode};
use crate::error::{AppError, Result};
use crate::model::BackendId;
use crate::sudo;
use crate::util::{is_root, render_argv};

use super::{App, RefreshPolicy};

/// Counts from one cache rebuild.
#[derive(Clone, Copy, Debug)]
pub(super) struct RefreshSummary {
    /// Rows produced by the backends that actually ran.
    pub fresh: usize,
    /// Rows written to the cache, including preserved rows from backends that
    /// were not part of this refresh.
    pub total: usize,
}

/// Rebuild `mode` from every enabled backend and persist it atomically.
///
/// `policy` decides whether root-requiring metadata refreshes may prompt for
/// sudo (`Explicit`) or must be skipped with an explanation (`Automatic`).
fn ensure_refresh_allowed(app: &App) -> Result<()> {
    if app.manager.ids().is_empty() {
        return Err(AppError::new(
            "no enabled package manager backend is available; check --backend/FZPM_BACKENDS and that the manager is installed",
        ));
    }
    if app.opts.dry_run {
        return Err(AppError::usage(
            "a cache refresh cannot run under --dry-run; remove --dry-run to rebuild the cache",
        ));
    }
    Ok(())
}

fn acquire_refresh_lock() -> Result<cache::RootLock> {
    // Hold the root shared lock for the whole refresh so `cache clear` cannot
    // delete the version directory between the backend queries and the write.
    // A filesystem without advisory locking may continue unlocked, but any
    // other lock failure is fatal: the refresh must not race a clear.
    cache::RootLock::acquire_shared_checked().map_err(|_| {
        AppError::new("could not acquire the fzpm cache lock; check permissions and retry")
    })
}

fn root_refresh_requests(app: &App, mode: Mode) -> Vec<RefreshRequest> {
    if app.opts.no_refresh {
        Vec::new()
    } else {
        app.manager.root_refreshes(mode)
    }
}

fn refresh_roots(app: &App, policy: RefreshPolicy, requests: &[RefreshRequest]) -> HashSet<String> {
    let mut root_refreshed = HashSet::new();
    match policy {
        RefreshPolicy::Explicit => run_root_refreshes(app, requests, &mut root_refreshed),
        RefreshPolicy::Automatic => {
            let remedy = if app.config.global.no_sudo {
                "FZPM_NO_SUDO is set; unset it or refresh that metadata as root"
            } else {
                "run `fzpm cache refresh` to update it"
            };
            for request in requests {
                app.out.warn(format!(
                    "{} metadata was not refreshed (requires sudo); {remedy}",
                    request.backend.label()
                ));
            }
        }
    }
    root_refreshed
}

fn persist_refresh(
    app: &App,
    mode: Mode,
    result: RefreshResult,
    generation: &str,
    generation_stale: bool,
) -> Result<(usize, usize)> {
    let failed: HashSet<String> = result
        .stats
        .iter()
        .filter(|stat| stat.error.is_some())
        .map(|stat| stat.backend.clone())
        .collect();
    let fresh_backends: HashSet<&str> = result
        .stats
        .iter()
        .filter(|stat| stat.is_fresh())
        .map(|stat| stat.backend.as_str())
        .collect();
    let mut packages = result.packages;
    let mut seen = HashSet::new();
    packages.retain(|pkg| seen.insert(pkg.key.clone()));
    let fresh = packages
        .iter()
        .filter(|pkg| fresh_backends.contains(pkg.backend.as_str()))
        .count();
    // Match the picker writer: keep rows from a failed backend unless the
    // whole snapshot predates an action that started a command. A view that is
    // merely incomplete because another backend was preserved is not a
    // generation change and must not erase this backend's rows.
    let keep_failed = !failed.is_empty() && !(generation_stale && mode == Mode::Updates);
    // Failed backends keep their error and unvisited backends get a preserved
    // statistic, so neither is fresh for a view that includes it. The
    // generation here only guards against an action that completed while the
    // refresh was in flight. The merge and write share one mode lock.
    let total = cache::write_refreshed(
        mode,
        packages,
        &failed,
        keep_failed,
        |pkg| !app.manager.allows(&pkg.backend),
        &result.stats,
        generation,
    )?
    .total;
    Ok((fresh, total))
}

fn log_refresh_summary(app: &App, mode: Mode, fresh: usize, total: usize, started: Instant) {
    let total_ms = started.elapsed().as_millis() as u64;
    let preserved = total.saturating_sub(fresh);
    if preserved == 0 {
        app.out.info(format!(
            "Cached {} in {}ms ({}).",
            crate::util::count_label(total, "package", "packages"),
            total_ms,
            mode.name()
        ));
    } else {
        app.out.info(format!(
            "Cached {} refreshed in {}ms ({}; {} preserved from failed or unrefreshed backends).",
            crate::util::count_label(fresh, "package", "packages"),
            total_ms,
            mode.name(),
            crate::util::count_label(preserved, "row", "rows")
        ));
    }
}

pub(super) fn refresh_and_cache(
    app: &App,
    mode: Mode,
    policy: RefreshPolicy,
) -> Result<RefreshSummary> {
    ensure_refresh_allowed(app)?;
    let _root_lock = acquire_refresh_lock()?;
    // Reap crash-left markers before capturing the token, so this refresh is
    // not immediately stale relative to the generation bump from reaping.
    cache::reap_dead_action_markers();
    // Record the generation this refresh observed: an action that bumps it
    // while the refresh is in flight makes this snapshot stale.
    let generation = cache::generation();
    let generation_stale = cache::generation_is_stale(mode);
    let started = Instant::now();
    app.out.info(format!(
        "Building {} cache from {}…",
        mode.name(),
        app.manager.labels().join(", ")
    ));

    let requests = root_refresh_requests(app, mode);
    let root_refreshed = refresh_roots(app, policy, &requests);

    let mut result = app.manager.refresh_blocking(mode);
    annotate_stats(app, mode, &mut result.stats, &requests, &root_refreshed);
    for error in &result.errors {
        app.out.warn(crate::util::one_line(error));
    }

    let (fresh, total) = persist_refresh(app, mode, result, &generation, generation_stale)?;
    log_refresh_summary(app, mode, fresh, total, started);
    Ok(RefreshSummary { fresh, total })
}

/// The shared `--no-refresh` error when a mode has no usable cache for this
/// view.
///
/// When no backend is available at all, suggesting a cache refresh would send
/// the user to a command that fails for the same reason. Name the real cause
/// instead.
pub(super) fn no_backend_error() -> AppError {
    AppError::new(
        "no enabled package manager backend is available; check --backend/FZPM_BACKENDS and that the manager is installed",
    )
}

pub(super) fn no_cache_error(app: &App, mode: Mode) -> AppError {
    if app.manager.ids().is_empty() {
        return no_backend_error();
    }
    let remedy = if super::no_sudo_blocks_refresh(app, mode) {
        format!(
            "unset FZPM_NO_SUDO (or refresh the metadata as root), then run `fzpm cache refresh --mode {}` first",
            mode.name()
        )
    } else {
        format!("run `fzpm cache refresh --mode {}` first", mode.name())
    };
    AppError::usage(format!(
        "the {} cache has no usable data for the enabled backends and --no-refresh was given; {remedy}",
        mode.name()
    ))
}

/// Choose whether an implicit rebuild should offer to escalate.
///
/// The empty/missing update cache is the one implicit case where we ask:
/// without the root-requiring data the command cannot answer the question it
/// was given. "Empty" is measured against the enabled backends, so a filter
/// that leaves no visible rows still receives the explicit refresh policy.
/// Other implicit rebuilds stay rootless.
pub(super) fn refresh_policy_for(app: &App, mode: Mode) -> RefreshPolicy {
    if app.opts.no_refresh {
        return RefreshPolicy::Automatic;
    }
    let empty = !cache::has_index(mode) || super::visible_index(app, mode).is_empty();
    if mode == Mode::Updates && empty {
        RefreshPolicy::Explicit
    } else {
        RefreshPolicy::Automatic
    }
}

/// Record how fresh each backend's data is after the refresh.
fn annotate_stats(
    app: &App,
    mode: Mode,
    stats: &mut [crate::model::BackendStat],
    requests: &[RefreshRequest],
    root_refreshed: &HashSet<String>,
) {
    for stat in stats {
        let Some(id) = BackendId::parse(&stat.backend) else {
            annotate_unknown_stat(stat, requests, root_refreshed);
            continue;
        };
        let built = crate::stat::build_stat(crate::stat::StatInput {
            backend: id.clone(),
            count: stat.count,
            duration_ms: stat.duration_ms,
            error: stat.error.clone(),
            note: app.manager.metadata_note(&id, mode),
            metadata_failed: app.manager.metadata_failed(&id, mode),
            needs_root_refresh: requests
                .iter()
                .any(|request| request.backend.as_str() == stat.backend),
            root_refreshed: root_refreshed.contains(&stat.backend),
        });
        stat.note = built.note;
        stat.metadata_stale = built.metadata_stale;
    }
}

/// Apply the refresh notes to a statistic whose backend name is not a built-in
/// id. It cannot carry backend metadata, but it may still belong to a requested
/// privileged refresh or be a failed listing.
fn annotate_unknown_stat(
    stat: &mut crate::model::BackendStat,
    requests: &[RefreshRequest],
    root_refreshed: &HashSet<String>,
) {
    let root_fresh = root_refreshed.contains(&stat.backend);
    if root_fresh {
        stat.note = Some(crate::stat::refresh_note_for(&stat.backend));
    }
    if !root_fresh
        && requests
            .iter()
            .any(|request| request.backend.as_str() == stat.backend)
    {
        stat.metadata_stale = true;
        let suffix = "metadata not refreshed (needs sudo or failed)";
        stat.note = Some(match stat.note.take() {
            Some(existing) => format!("{existing}; {suffix}"),
            None => suffix.to_string(),
        });
    }
    if stat.error.is_some() {
        stat.note = None;
    }
}

/// Explain why an explicit refresh is about to ask for sudo, authenticate
/// once, and then run the privileged metadata refreshes.
fn announce_root_refresh(app: &App, requests: &[RefreshRequest]) {
    let labels: Vec<&str> = requests
        .iter()
        .map(|request| request.backend.label())
        .collect();
    app.out.info(format!(
        "Refreshing {} metadata requires administrator privileges. Without sudo, fzpm can only use the metadata your system last refreshed, which may be out of date.",
        labels.join(", ")
    ));
}

/// Authenticate once for every root-requiring request. Returns false when the
/// privileged refreshes must be skipped.
fn authenticate_root_refresh(app: &App, requests: &[RefreshRequest]) -> bool {
    let needs_sudo = requests
        .iter()
        .any(|request| request.needs_root && sudo::required(&app.config));
    if needs_sudo
        && let Err(err) =
            sudo::ensure_authenticated(&app.out, &app.config, "refresh package metadata")
    {
        app.out
            .warn(format!("skipping the privileged metadata refresh: {err}"));
        return false;
    }
    true
}

/// Resolve every request first, keeping request order. Backends that must be
/// skipped become warnings in the same position.
fn resolve_refresh_actions(app: &App, requests: &[RefreshRequest]) -> Vec<RefreshAction> {
    let mut actions = Vec::new();
    for request in requests {
        if request.needs_root && !is_root() && app.config.global.no_sudo {
            actions.push(RefreshAction::Skip(format!(
                "skipping {} metadata refresh because sudo is disabled (FZPM_NO_SUDO)",
                request.backend.label()
            )));
            continue;
        }
        let mut argv = request.argv.clone();
        if request.needs_root && sudo::required(&app.config) {
            argv.insert(0, "sudo".into());
            argv.insert(1, "--".into());
        }
        actions.push(RefreshAction::Run(RefreshCommand {
            backend: request.backend.clone(),
            label: request.label.clone(),
            argv,
        }));
    }
    actions
}

fn run_refresh_actions_serially(
    app: &App,
    actions: Vec<RefreshAction>,
    refreshed: &mut HashSet<String>,
) {
    for action in actions {
        match action {
            RefreshAction::Skip(message) => app.out.warn(message),
            RefreshAction::Run(command) => match execute_refresh(app, &command) {
                Ok(()) => {
                    refreshed.insert(command.backend.as_str().to_string());
                }
                Err(err) => app.out.warn(format!("{}: {err}", command.backend.label())),
            },
        }
    }
}

fn run_refresh_actions_parallel(
    app: &App,
    actions: &[RefreshAction],
    refreshed: &mut HashSet<String>,
) {
    // Show every skipped backend and every command up front, then run the
    // commands concurrently and replay their captured output in request order.
    // Different package managers use different locks, so they do not contend.
    for action in actions {
        if let RefreshAction::Skip(message) = action {
            app.out.warn(message);
        }
    }
    let commands: Vec<&RefreshCommand> = actions
        .iter()
        .filter_map(|action| match action {
            RefreshAction::Run(command) => Some(command),
            RefreshAction::Skip(_) => None,
        })
        .collect();
    for command in &commands {
        app.out.info(format!(
            "==> {}\n$ {}",
            command.label,
            render_argv(&command.argv)
        ));
    }

    let results = run_refreshes_parallel(&commands);
    for (command, result) in commands.into_iter().zip(results) {
        match result {
            Ok(output) => {
                replay(&output.stdout, app.opts.json);
                replay(&output.stderr, true);
                if output.status.success() {
                    refreshed.insert(command.backend.as_str().to_string());
                } else {
                    app.out.warn(format!(
                        "{}: command failed ({})",
                        command.backend.label(),
                        output.status
                    ));
                }
            }
            Err(err) => app.out.warn(format!("{}: {err}", command.backend.label())),
        }
    }
}

fn run_root_refreshes(app: &App, requests: &[RefreshRequest], refreshed: &mut HashSet<String>) {
    if requests.is_empty() {
        return;
    }
    announce_root_refresh(app, requests);
    if !authenticate_root_refresh(app, requests) {
        return;
    }
    let actions = resolve_refresh_actions(app, requests);
    let command_count = actions
        .iter()
        .filter(|action| matches!(action, RefreshAction::Run(_)))
        .count();
    // The common case is a single root-requiring backend. Keep its output live
    // and inherited instead of buffering it.
    if command_count <= 1 {
        run_refresh_actions_serially(app, actions, refreshed);
    } else {
        run_refresh_actions_parallel(app, &actions, refreshed);
    }
}

/// One resolved refresh command, including its sudo prefix.
struct RefreshCommand {
    backend: BackendId,
    label: String,
    argv: Vec<String>,
}

enum RefreshAction {
    Skip(String),
    Run(RefreshCommand),
}

fn execute_refresh(app: &App, command: &RefreshCommand) -> std::result::Result<(), String> {
    app.out.info(format!(
        "==> {}\n$ {}",
        command.label,
        render_argv(&command.argv)
    ));

    let mut process = Command::new(&command.argv[0]);
    process.args(&command.argv[1..]).stdin(Stdio::null());
    if app.opts.json {
        let output = process
            .output()
            .map_err(|e| format!("failed to start {}: {e}", command.argv[0]))?;
        replay(&output.stdout, true);
        replay(&output.stderr, true);
        if !output.status.success() {
            return Err(format!("command failed ({})", output.status));
        }
    } else {
        let status = process
            .status()
            .map_err(|e| format!("failed to start {}: {e}", command.argv[0]))?;
        if !status.success() {
            return Err(format!("command failed ({status})"));
        }
    }
    Ok(())
}

/// Run resolved refresh commands concurrently, joining in input order.
fn run_refreshes_parallel(
    commands: &[&RefreshCommand],
) -> Vec<std::result::Result<std::process::Output, String>> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = commands
            .iter()
            .map(|command| scope.spawn(move || capture_refresh(command)))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("refresh worker panicked"))
            .collect()
    })
}

fn capture_refresh(command: &RefreshCommand) -> std::result::Result<std::process::Output, String> {
    let mut process = Command::new(&command.argv[0]);
    process
        .args(&command.argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    process
        .output()
        .map_err(|e| format!("failed to start {}: {e}", command.argv[0]))
}

/// Write captured command output to the same stream it would have inherited.
fn replay(bytes: &[u8], to_stderr: bool) {
    use std::io::Write;
    if bytes.is_empty() {
        return;
    }
    if to_stderr {
        let _ = std::io::stderr().write_all(bytes);
    } else {
        let _ = std::io::stdout().write_all(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn parallel_refreshes_keep_request_order() {
        let commands = [
            RefreshCommand {
                backend: BackendId::Pacman,
                label: "slow".into(),
                argv: vec!["sh".into(), "-c".into(), "sleep 0.1; printf slow".into()],
            },
            RefreshCommand {
                backend: BackendId::Apt,
                label: "fast".into(),
                argv: vec!["sh".into(), "-c".into(), "printf fast".into()],
            },
        ];
        let refs: Vec<&RefreshCommand> = commands.iter().collect();
        let results = run_refreshes_parallel(&refs);
        assert_eq!(results.len(), 2);
        assert_eq!(
            String::from_utf8_lossy(&results[0].as_ref().unwrap().stdout),
            "slow"
        );
        assert_eq!(
            String::from_utf8_lossy(&results[1].as_ref().unwrap().stdout),
            "fast"
        );
    }
}
