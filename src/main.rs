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
    let cli = Cli::parse();
    let code = match run(cli) {
        Ok(code) => code,
        Err(err) => {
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
    };
    std::process::exit(code);
}

fn run(cli: Cli) -> Result<i32> {
    // The internal preview command must not be affected by global option
    // parsing surprises; it only needs the runtime configuration.
    if let Cmd::Preview { key } = &cli.command {
        let config = Config::from_env();
        return match preview::render(&config, key) {
            Ok(()) => Ok(0),
            Err(err) => {
                eprintln!("fzpm: preview: {err}");
                Ok(1)
            }
        };
    }

    let mut config = Config::from_env();
    if !cli.backend.is_empty() {
        let mut ids = Vec::new();
        for value in &cli.backend {
            // Accept the same aliases as FZPM_BACKENDS (`arch`, `debian`,
            // `paru`, `yay`, ...) but still reject unknown/custom names on the
            // command line.
            match BackendId::parse(value) {
                Some(id)
                    if matches!(
                        &id,
                        BackendId::Pacman
                            | BackendId::Aur
                            | BackendId::Flatpak
                            | BackendId::Apt
                            | BackendId::Dnf
                    ) =>
                {
                    ids.push(id)
                }
                _ => {
                    return Err(AppError::usage(format!(
                        "unknown backend '{value}' (expected pacman, aur, flatpak, apt or dnf)"
                    )));
                }
            }
        }
        config.enabled = Some(ids);
    }

    let opts = Options {
        yes: cli.yes,
        dry_run: cli.dry_run,
        json: cli.json,
        quiet: cli.quiet,
        no_refresh: cli.no_refresh,
        refresh_timeout: cli.refresh_timeout,
    };
    let app = App::new(config, opts);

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
            let kind = match (available, installed, updates) {
                (_, true, true) | (true, true, _) | (true, _, true) => {
                    return Err(AppError::usage(
                        "choose only one of --available, --installed or --updates",
                    ));
                }
                (_, _, true) => ListKind::Updates,
                (_, true, _) => ListKind::Installed,
                _ => ListKind::Available,
            };
            flow::list(&app, kind, refresh, limit)
        }
        Cmd::Search {
            query,
            installed,
            updates,
            refresh,
            limit,
        } => {
            if installed && updates {
                return Err(AppError::usage(
                    "choose only one of --installed or --updates",
                ));
            }
            let kind = if updates {
                ListKind::Updates
            } else if installed {
                ListKind::Installed
            } else {
                ListKind::Available
            };
            flow::search(&app, &query, kind, refresh, limit)
        }
        Cmd::Cache { command } => match command {
            CacheCmd::Refresh { mode } => {
                let mut modes = Vec::new();
                for value in &mode {
                    match value.as_str() {
                        "all" => {
                            modes.extend(Mode::all());
                        }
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
                modes.sort_by_key(|m| m.name());
                modes.dedup_by_key(|m| m.name());
                flow::cache_refresh(&app, &modes, &cli.backend)
            }
            CacheCmd::Info => flow::cache_info(&app),
            CacheCmd::Clear => flow::cache_clear(&app),
            CacheCmd::Path => {
                outln!("{}", flow::cache_root_path());
                Ok(0)
            }
        },
        Cmd::Preview { key } => {
            preview::render(&app.config, &key).map_err(AppError::new)?;
            Ok(0)
        }
    }
}
