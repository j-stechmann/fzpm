// SPDX-License-Identifier: GPL-2.0-only

use clap::Parser;
use serde::Serialize;

use fzpm::backend::Config;
use fzpm::cache::Mode;
use fzpm::cli::{CacheCmd, Cli, Cmd};
use fzpm::error::{AppError, Result};
use fzpm::flow::{App, ListKind, Options};
use fzpm::model::BackendId;
use fzpm::outln;
use fzpm::{flow, preview};

fn main() {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            // Help/version are not failures and keep clap's usual output.
            if matches!(
                err.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                err.exit();
            }
            if std::env::args().any(|arg| arg == "--json") {
                let code = if err.exit_code() == 0 {
                    2
                } else {
                    err.exit_code()
                };
                let error = AppError {
                    message: err.to_string(),
                    code,
                };
                std::process::exit(report_error(&error));
            }
            err.exit();
        }
    };
    let code = match run(cli) {
        Ok(code) => code,
        Err(err) => report_error(&err),
    };
    std::process::exit(code);
}

fn report_error(err: &AppError) -> i32 {
    // JSON error object on stdout so scripts can still parse output.
    if std::env::args().any(|arg| arg == "--json") {
        #[derive(Serialize)]
        struct JsonError<'a> {
            success: bool,
            error: &'a str,
            exit_code: i32,
        }
        let value = JsonError {
            success: false,
            error: &err.message,
            exit_code: err.code,
        };
        outln!("{}", serde_json::to_string(&value).unwrap_or_default());
    }
    if err.code != 130 {
        eprintln!("fzpm: {}", err.message);
    }
    err.code
}

fn run(cli: Cli) -> Result<i32> {
    // The internal preview command bypasses the normal picker setup; it only
    // needs the runtime configuration plus any explicit backend filter.
    if let Cmd::Preview { key } = &cli.command {
        let mut config = Config::from_env();
        apply_backend_filter(&cli.backend, &mut config)?;
        return match preview::render(&config, key) {
            Ok(()) => Ok(0),
            Err(err) => {
                eprintln!("fzpm: preview: {err}");
                Ok(1)
            }
        };
    }

    let mut config = Config::from_env();
    apply_backend_filter(&cli.backend, &mut config)?;

    let app = App::new(config, options_from_cli(&cli));
    match cli.command {
        Cmd::Install { packages } => flow::install(&app, packages),
        Cmd::Update { all, packages } => {
            if all && !packages.is_empty() {
                return Err(AppError::usage(
                    "use either package names or --all, not both",
                ));
            }
            flow::update(&app, packages, all)
        }
        Cmd::Remove { packages } => flow::remove(&app, packages),
        Cmd::List {
            available,
            installed,
            updates,
            refresh,
            limit,
        } => {
            let kind = list_kind(available, installed, updates)?;
            flow::list(&app, kind, refresh, limit)
        }
        Cmd::Search {
            query,
            installed,
            updates,
            refresh,
            limit,
        } => {
            let kind = search_kind(installed, updates)?;
            flow::search(&app, &query, kind, refresh, limit)
        }
        Cmd::Cache { command } => match command {
            CacheCmd::Refresh { mode } => {
                let modes = cache_modes(&mode)?;
                flow::cache_refresh(&app, &modes)
            }
            CacheCmd::Info => flow::cache_info(&app),
            CacheCmd::Clear => flow::cache_clear(&app),
            CacheCmd::Path => flow::cache_path(&app),
        },
        Cmd::Preview { .. } => unreachable!("the preview command is handled before backend setup"),
    }
}

fn options_from_cli(cli: &Cli) -> Options {
    Options {
        yes: cli.yes,
        dry_run: cli.dry_run,
        json: cli.json,
        quiet: cli.quiet,
        no_refresh: cli.no_refresh,
        refresh_timeout: cli.refresh_timeout,
    }
}

/// Restrict the detected backends to the ones given on the command line.
///
/// The accepted aliases match `FZPM_BACKENDS` (`arch`, `debian`, `paru`,
/// `yay`, ...), but unknown/custom names are rejected here.
fn apply_backend_filter(values: &[String], config: &mut Config) -> Result<()> {
    if values.is_empty() {
        return Ok(());
    }
    let mut ids = Vec::new();
    for value in values {
        match BackendId::parse(value).filter(|id| id.is_builtin()) {
            Some(id) => ids.push(id),
            None => {
                return Err(AppError::usage(format!(
                    "unknown backend '{value}' (expected pacman, aur, flatpak, apt or dnf)"
                )));
            }
        }
    }
    config.enabled = Some(ids);
    Ok(())
}

fn list_kind(available: bool, installed: bool, updates: bool) -> Result<ListKind> {
    match (available, installed, updates) {
        (_, true, true) | (true, true, _) | (true, _, true) => Err(AppError::usage(
            "choose only one of --available, --installed or --updates",
        )),
        (_, _, true) => Ok(ListKind::Updates),
        (_, true, _) => Ok(ListKind::Installed),
        _ => Ok(ListKind::Available),
    }
}

fn search_kind(installed: bool, updates: bool) -> Result<ListKind> {
    match (installed, updates) {
        (true, true) => Err(AppError::usage(
            "choose only one of --installed or --updates",
        )),
        (_, true) => Ok(ListKind::Updates),
        (true, _) => Ok(ListKind::Installed),
        _ => Ok(ListKind::Available),
    }
}

fn cache_modes(values: &[String]) -> Result<Vec<Mode>> {
    let mut modes = Vec::new();
    for value in values {
        match value.as_str() {
            "all" => modes.extend(Mode::all()),
            "available" | "install" => modes.push(Mode::Available),
            "installed" | "remove" => modes.push(Mode::Installed),
            "updates" | "update" => modes.push(Mode::Updates),
            other => {
                return Err(AppError::usage(format!(
                    "unknown cache mode '{other}' (expected available, installed, updates or all)"
                )));
            }
        }
    }
    modes.sort_by_key(|mode| mode.name());
    modes.dedup_by_key(|mode| mode.name());
    Ok(modes)
}
