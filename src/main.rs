// SPDX-License-Identifier: GPL-2.0-only

#[cfg(unix)]
use std::io::Read;
use std::io::{IsTerminal, Write};

use clap::Parser;
use serde::Serialize;

use fzpm::backend::Config;
use fzpm::cache::Mode;
use fzpm::cli::{CacheCmd, Cli, Cmd};
use fzpm::error::{AppError, Result};
use fzpm::flow::{App, Options};
use fzpm::model::BackendId;
use fzpm::outln;
use fzpm::{flow, preview, terminal};

fn main() {
    // A desktop entry passes `--terminal`. Without a TTY, become the
    // launcher that opens a terminal running this same command.
    if terminal_launch_requested()
        && !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal())
        && std::env::var_os("FZPM_TERMINAL_CHILD").is_none()
    {
        terminal::launch();
    }

    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let json = json_requested();
            // Help/version are not failures and keep clap's usual output,
            // except that --version can also be requested as JSON.
            if matches!(err.kind(), clap::error::ErrorKind::DisplayVersion) && json {
                outln!(
                    "{{\"version\":{}}}",
                    serde_json::to_string(env!("CARGO_PKG_VERSION")).unwrap_or_default()
                );
                std::process::exit(0);
            }
            if matches!(
                err.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                err.exit();
            }
            if json {
                let code = if err.exit_code() == 0 {
                    2
                } else {
                    err.exit_code()
                };
                let error = AppError {
                    message: clap_error_message(&err),
                    code,
                };
                std::process::exit(report_error(&error, true));
            }
            err.exit();
        }
    };
    let json = cli.json;
    let hold = cli.hold;
    let code = match run(cli) {
        Ok(code) => code,
        Err(err) => report_error(&err, json),
    };
    if hold && !json && std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        pause_any_key();
    }
    std::process::exit(code);
}

/// Drop keys typed while the package manager was running, so they cannot
/// dismiss the hold prompt before the result is readable.
#[cfg(unix)]
fn discard_pending_input() {
    // TCIFLUSH only: flushing output could drop the completion summary.
    let _ = unsafe { libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) };
}

#[cfg(not(unix))]
fn discard_pending_input() {}

/// Wait for a single key press. The terminal is put in non-canonical mode so
/// the window closes without requiring Enter; any failure falls back to a
/// line read.
fn pause_any_key() {
    // Input typed during the action is already queued; discard it so the read
    // below only sees a key pressed after the prompt appeared.
    discard_pending_input();
    eprint!("\nPress any key to close. ");
    let _ = std::io::stderr().flush();
    #[cfg(unix)]
    {
        match RawMode::enable() {
            Some(_raw) => {
                let mut byte = [0u8; 1];
                let _ = std::io::stdin().read(&mut byte);
            }
            None => {
                let _ = std::io::stdin().read_line(&mut String::new());
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}

#[cfg(unix)]
struct RawMode {
    original: libc::termios,
}

#[cfg(unix)]
impl RawMode {
    fn enable() -> Option<Self> {
        unsafe {
            let mut original: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut original) != 0 {
                return None;
            }
            let mut raw = original;
            raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
            raw.c_cc[libc::VMIN] = 1;
            raw.c_cc[libc::VTIME] = 0;
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) != 0 {
                return None;
            }
            Some(Self { original })
        }
    }
}

#[cfg(unix)]
impl Drop for RawMode {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.original);
        }
    }
}

/// Whether the command line asks fzpm to ensure it runs inside a terminal.
/// Arguments after `--` are package names, and help/version never launch one.
fn terminal_launch_requested() -> bool {
    let mut requested = false;
    for arg in std::env::args_os().skip(1) {
        let value = arg.to_string_lossy();
        match value.as_ref() {
            "--" => break,
            "-h" | "--help" | "-V" | "--version" => return false,
            "--terminal" => requested = true,
            _ => {}
        }
    }
    requested
}

/// Whether `--json` was requested before the argument separator. Positional
/// package names after `--` must not turn human output into JSON.
fn json_requested() -> bool {
    for arg in std::env::args_os().skip(1) {
        if arg == "--" {
            return false;
        }
        if arg == "--json" {
            return true;
        }
    }
    false
}

fn first_positional_is_cache() -> bool {
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let value = arg.to_string_lossy();
        if value == "--" {
            return false;
        }
        if value == "--backend" || value == "--refresh-timeout" {
            args.next();
            continue;
        }
        if value.starts_with('-') {
            continue;
        }
        return value == "cache";
    }
    false
}

/// The first line of a clap error without its `error:` prefix. The full usage
/// text (which can mention the hidden preview command) is left to the human
/// path and is not placed in the machine-readable field.
fn clap_error_message(err: &clap::Error) -> String {
    if matches!(
        err.kind(),
        clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
            | clap::error::ErrorKind::MissingSubcommand
    ) {
        let cache = first_positional_is_cache();
        return if cache {
            "`fzpm cache` requires a subcommand: refresh, info, clear or path".to_string()
        } else {
            "a subcommand is required; run `fzpm --help` for usage".to_string()
        };
    }
    err.to_string()
        .lines()
        .find(|line| !line.trim().is_empty())
        .map(str::trim)
        .map(|line| line.strip_prefix("error: ").unwrap_or(line))
        .unwrap_or("invalid arguments")
        .to_string()
}

fn report_error(err: &AppError, json: bool) -> i32 {
    // JSON error object on stdout so scripts can still parse output.
    if json {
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
        eprintln!("fzpm: {}", fzpm::util::one_line(&err.message));
    }
    err.code
}

fn run(cli: Cli) -> Result<i32> {
    // The internal preview command bypasses the normal picker setup; it only
    // needs the runtime configuration plus any explicit backend filter.
    if let Cmd::Preview { key } = &cli.command {
        let mut config = Config::from_env()?;
        apply_backend_filter(&cli.backend, &mut config)?;
        return match preview::render(&config, key) {
            Ok(()) => Ok(0),
            Err(err) => {
                eprintln!("fzpm: preview: {err}");
                Ok(1)
            }
        };
    }

    let mut config = Config::from_env()?;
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
        Cmd::Remove {
            no_autoremove,
            packages,
        } => flow::remove(&app, packages, !no_autoremove),
        Cmd::List {
            available,
            installed,
            updates,
            refresh,
            limit,
        } => {
            let mode = list_mode(available, installed, updates)?;
            flow::list(&app, mode, refresh, limit)
        }
        Cmd::Search {
            query,
            installed,
            updates,
            refresh,
            limit,
        } => {
            let mode = search_mode(installed, updates)?;
            flow::search(&app, &query, mode, refresh, limit)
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
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match BackendId::parse(value) {
            Some(id) => ids.push(id),
            None => {
                return Err(AppError::usage(format!(
                    "unknown backend '{value}' (expected pacman, aur, flatpak, apt or dnf)"
                )));
            }
        }
    }
    config.global.enabled = Some(ids);
    Ok(())
}

fn list_mode(available: bool, installed: bool, updates: bool) -> Result<Mode> {
    match (available, installed, updates) {
        (_, true, true) | (true, true, _) | (true, _, true) => Err(AppError::usage(
            "choose only one of --available, --installed or --updates",
        )),
        (_, _, true) => Ok(Mode::Updates),
        (_, true, _) => Ok(Mode::Installed),
        _ => Ok(Mode::Available),
    }
}

fn search_mode(installed: bool, updates: bool) -> Result<Mode> {
    match (installed, updates) {
        (true, true) => Err(AppError::usage(
            "choose only one of --installed or --updates",
        )),
        (_, true) => Ok(Mode::Updates),
        (true, _) => Ok(Mode::Installed),
        _ => Ok(Mode::Available),
    }
}

fn cache_modes(values: &[String]) -> Result<Vec<Mode>> {
    let mut modes = Vec::new();
    for value in values {
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match value {
            "all" => modes.extend(Mode::all()),
            other => match Mode::from_cli_alias(other) {
                Some(mode) => modes.push(mode),
                None => {
                    return Err(AppError::usage(format!(
                        "unknown cache mode '{other}' (expected available, installed, updates or all)"
                    )));
                }
            },
        }
    }
    if modes.is_empty() {
        return Err(AppError::usage(
            "at least one cache mode is required (available, installed, updates or all)",
        ));
    }
    modes.sort_by_key(|mode| mode.name());
    modes.dedup_by_key(|mode| mode.name());
    Ok(modes)
}
