// SPDX-License-Identifier: GPL-2.0-only

#[macro_export]
macro_rules! outln {
    () => { $crate::util::safe_println(format_args!("")) };
    ($($arg:tt)*) => { $crate::util::safe_println(format_args!($($arg)*)) };
}

mod backend;
mod cache;
mod cli;
mod error;
mod flow;
mod model;
mod output;
mod picker;
mod preview;
mod util;

use clap::Parser;
use serde::Serialize;

use crate::backend::Config;
use crate::cache::Mode;
use crate::cli::{CacheCmd, Cli, Cmd};
use crate::error::{AppError, Result};
use crate::flow::{App, ListKind, Options};
use crate::model::BackendId;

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
            match value.as_str() {
                "pacman" | "aur" | "flatpak" | "apt" | "dnf" => {
                    ids.push(BackendId::parse(value).expect("known backend"))
                }
                other => {
                    return Err(AppError::usage(format!(
                        "unknown backend '{other}' (expected pacman, aur, flatpak, apt or dnf)"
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
