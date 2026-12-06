// SPDX-License-Identifier: GPL-2.0-only

use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "fzpm",
    version,
    about = "Instant fzf frontend for any package manager",
    long_about = "fzpm launches fzf against a pre-built package cache so you can pick \
packages immediately, while package-manager backends refresh the cache and stream new \
results into the picker live.\n\nIt works with pacman/AUR (paru or yay), flatpak, apt and \
dnf, and can run fully non-interactively for automation with --yes, --json and explicit \
package names. Actions do not ask for confirmation unless FZPM_CONFIRM is set; --yes \
skips that prompt.",
    after_help = "EXAMPLES:\n  \
fzpm install                       pick packages interactively and install them\n  \
fzpm install -y neovim ripgrep     non-interactive install (no picker, no prompt)\n  \
fzpm update                        pick from packages that have updates\n  \
fzpm update --all -y               update everything non-interactively\n  \
fzpm remove                        pick installed packages and remove them\n  \
fzpm remove --no-autoremove foo    remove only foo, keeping unneeded dependencies\n  \
fzpm search --json neovim          machine-readable search of the cache\n  \
fzpm cache refresh                 refresh the enabled backend cache\n  \
fzpm list --updates --json         list cached updates as JSON\n\n\
CACHE:\n  \
The cache lives in $XDG_CACHE_HOME/fzpm (or ~/.cache/fzpm). Interactive runs show the \
existing cache instantly and refresh it in the background; new results are appended to \
the fzf list as each backend responds. Backends cache the package lists the managers \
report; fzpm does not resolve repositories or versions itself. The info card asks the \
manager for details, and the install command lets the manager choose. Different package \
managers remain separate entries. Typing in the picker matches package names only; \
versions, repositories and descriptions are available in the preview card.\n\n\
AUTOMATION:\n  \
Passing explicit package names skips fzf; actions run without a confirmation prompt unless \
FZPM_CONFIRM is set; --json writes a \
single JSON result to stdout and human output to stderr. With FZPM_CONFIRM set, a \
non-interactive session refuses to make changes unless --yes is given (exit code 2).",
    disable_help_subcommand = true
)]
pub struct Cli {
    /// Skip the confirmation prompt that FZPM_CONFIRM enables.
    #[arg(short = 'y', long, global = true)]
    pub yes: bool,

    /// Show the planned commands without executing a package action, cache refresh or cache deletion.
    #[arg(long, global = true)]
    pub dry_run: bool,

    /// Machine-readable output on stdout (human output goes to stderr).
    #[arg(long, global = true)]
    pub json: bool,

    /// Suppress informational messages.
    #[arg(short = 'q', long, global = true)]
    pub quiet: bool,

    /// Never refresh caches; use only the existing cache.
    #[arg(long, global = true)]
    pub no_refresh: bool,

    /// Maximum seconds to wait for a background cache refresh before cancelling it.
    #[arg(long, global = true, default_value_t = 20, value_name = "SECS")]
    pub refresh_timeout: u64,

    /// Limit to these backends (repeatable or comma separated).
    #[arg(long, global = true, value_delimiter = ',', value_name = "BACKEND")]
    pub backend: Vec<String>,

    /// Wait for a key press before exiting (used by desktop launchers).
    #[arg(long, global = true)]
    pub hold: bool,

    /// Open this command in a terminal when none is attached (used by desktop entries).
    #[arg(long, global = true)]
    pub terminal: bool,

    #[command(subcommand)]
    pub command: Cmd,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Install packages (interactive picker when no package names are given).
    Install {
        /// Package names; skips the picker when present.
        #[arg(value_name = "PACKAGE")]
        packages: Vec<String>,
    },

    /// Update packages that have updates available (use --all for everything).
    Update {
        /// Update every package that has an update.
        #[arg(short = 'a', long)]
        all: bool,
        /// Package names; skips the picker when present.
        #[arg(value_name = "PACKAGE")]
        packages: Vec<String>,
    },

    /// Remove installed packages.
    Remove {
        /// Keep dependencies that are no longer needed installed.
        #[arg(long)]
        no_autoremove: bool,
        /// Package names; skips the picker when present.
        #[arg(value_name = "PACKAGE")]
        packages: Vec<String>,
    },

    /// Print cached packages (available, installed or updates).
    List {
        /// List packages available for installation (default).
        #[arg(long)]
        available: bool,
        /// List installed packages.
        #[arg(long)]
        installed: bool,
        /// List packages that have updates.
        #[arg(long)]
        updates: bool,
        /// Refresh the cache before listing.
        #[arg(long)]
        refresh: bool,
        /// Limit the number of results.
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },

    /// Search the cached package index.
    Search {
        /// Case-insensitive substring matched against the package name only.
        query: String,
        /// Search installed packages instead of available ones.
        #[arg(long)]
        installed: bool,
        /// Search packages that have updates.
        #[arg(long)]
        updates: bool,
        /// Refresh the cache before searching.
        #[arg(long)]
        refresh: bool,
        /// Limit the number of results.
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },

    /// Manage the package cache.
    Cache {
        #[command(subcommand)]
        command: CacheCmd,
    },

    /// Internal: render the fzf preview card for a package key.
    #[command(name = "__preview", hide = true)]
    Preview {
        #[arg(value_name = "KEY")]
        key: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum CacheCmd {
    /// Refresh backend caches (available, installed, updates or all).
    Refresh {
        /// Modes to refresh: available, installed, updates, all (comma separated).
        #[arg(
            long,
            value_delimiter = ',',
            default_value = "all",
            value_name = "MODE"
        )]
        mode: Vec<String>,
    },
    /// Show cache location, age and per-backend statistics.
    Info,
    /// Delete cached data for every cache version.
    Clear,
    /// Print the cache directory.
    Path,
}
