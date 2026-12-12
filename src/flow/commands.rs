// SPDX-License-Identifier: GPL-2.0-only

//! Non-interactive commands: `list`, `search` and `cache`.

use crate::cache::{self, Mode};
use crate::error::{AppError, Result};
use crate::model::Package;
use crate::util::count_label;

use super::refresh::{no_backend_error, no_cache_error, refresh_and_cache};
use super::report::JsonPackage;
use super::{App, RefreshPolicy};

mod cache_cmd;
mod list;
mod search;

pub use cache_cmd::{cache_clear, cache_info, cache_path, cache_refresh};
pub use list::list;
pub use search::search;

/// Ensure `mode` has a usable cache, rebuilding it when allowed.
///
/// `explicit` is true for `--refresh`: that may ask for sudo. An implicit
/// refresh stays rootless.
fn ensure_cache(app: &App, mode: Mode, explicit: bool) -> Result<()> {
    // Asking for an explicit rebuild while also forbidding refreshes is
    // contradictory. Reject it before touching either the cache or a package
    // manager, exactly like `cache refresh`.
    if explicit && app.opts.no_refresh {
        return Err(AppError::usage(
            "`--refresh` cannot be combined with --no-refresh; remove --no-refresh to rebuild the cache",
        ));
    }
    if explicit && app.opts.dry_run {
        return Err(AppError::usage(
            "`--refresh` cannot be combined with --dry-run; remove --dry-run to rebuild the cache",
        ));
    }
    let usable = super::cache_is_usable(app, mode)?;
    if !explicit && usable && !app.manager.is_stale(mode)? {
        return Ok(());
    }
    if app.opts.no_refresh || app.opts.dry_run {
        if !usable {
            if app.manager.ids().is_empty() {
                return Err(no_backend_error());
            }
            if app.opts.dry_run && !app.opts.no_refresh {
                return Err(AppError::usage(format!(
                    "the {} cache has no usable data and --dry-run does not refresh it; run `fzpm cache refresh --mode {}` first",
                    mode.name(),
                    mode.name()
                )));
            }
            return Err(no_cache_error(app, mode));
        }
        // A stale cache is still better than failing when refreshing is off.
        return Ok(());
    }
    let policy = if explicit {
        RefreshPolicy::Explicit
    } else {
        RefreshPolicy::Automatic
    };
    refresh_and_cache(app, mode, policy)?;
    Ok(())
}

/// Deep-load the record set, rebuilding once if the cheap gate passed but the
/// records failed validation. This keeps the common path to one full read.
fn coherent_packages(app: &App, mode: Mode) -> Result<Vec<Package>> {
    if let Some(snapshot) = cache::load_coherent(mode)? {
        return Ok(snapshot.packages);
    }
    if app.opts.no_refresh || app.opts.dry_run {
        return Err(AppError::usage(format!(
            "the {} cache is incomplete and cannot be refreshed under --no-refresh/--dry-run; run `fzpm cache refresh --mode {}` without those flags",
            mode.name(),
            mode.name()
        )));
    }
    refresh_and_cache(app, mode, RefreshPolicy::Automatic)?;
    cache::load_coherent(mode)?
        .map(|snapshot| snapshot.packages)
        .ok_or_else(|| {
            AppError::new(format!(
                "the {} cache is still incomplete after rebuilding it; retry",
                mode.name()
            ))
        })
}

/// An empty cache view is not a current "nothing to do" answer when the last
/// rebuild failed or reused stale metadata.
fn ensure_empty_view_is_current(app: &App, mode: Mode) -> Result<()> {
    if super::visible_index(app, mode)?.is_empty()
        && let Some(err) = super::stale_empty_view_error(app, mode)?
    {
        return Err(err);
    }
    Ok(())
}

/// A non-empty view can still be built from metadata that was not refreshed.
/// Surface it instead of presenting the rows as a complete current answer.
fn warn_stale_view(app: &App, mode: Mode) -> Result<()> {
    if super::visible_index(app, mode)?.is_empty() {
        return Ok(());
    }
    if app.manager.is_stale(mode)? {
        app.out.warn(format!(
            "the {} cache is stale because a backend did not refresh successfully or the system changed; results may be outdated",
            mode.name()
        ));
    } else if app.manager.metadata_is_stale(mode) {
        app.out.warn(format!(
            "the {} cache used metadata that was not refreshed successfully; results may be incomplete",
            mode.name()
        ));
    }
    Ok(())
}

pub(super) fn print_packages(
    app: &App,
    packages: &[Package],
    noun: &str,
    plural: &str,
) -> Result<()> {
    if app.opts.json {
        let json: Vec<JsonPackage> = packages.iter().map(JsonPackage::from).collect();
        app.out.print_json(&json)?;
        return Ok(());
    }
    for pkg in packages {
        app.out.essential(pkg.display());
    }
    app.out.note(count_label(packages.len(), noun, plural));
    Ok(())
}
