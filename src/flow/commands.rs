// SPDX-License-Identifier: GPL-2.0-only

//! Non-interactive commands: `list`, `search` and `cache`.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::cache::{self, Mode};
use crate::error::{AppError, Result};
use crate::model::{BackendStat, Package};
use crate::util::{count_label, format_timestamp, truncate};

use super::refresh::{no_cache_error, refresh_and_cache};
use super::report::JsonPackage;
use super::{App, RefreshPolicy};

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
    let usable = super::cache_is_usable(app, mode);
    if !explicit && usable && !app.manager.is_stale(mode) {
        return Ok(());
    }
    if app.opts.no_refresh {
        if !usable {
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

/// An empty cache view is not a current "nothing to do" answer when the last
/// rebuild failed or reused stale metadata.
fn ensure_empty_view_is_current(app: &App, mode: Mode) -> Result<()> {
    if super::visible_index(app, mode).is_empty()
        && let Some(err) = super::stale_empty_view_error(app, mode)
    {
        return Err(err);
    }
    Ok(())
}

pub fn list(app: &App, kind: ListKind, refresh: bool, limit: Option<usize>) -> Result<i32> {
    let mode = kind.mode();
    ensure_cache(app, mode, refresh)?;
    ensure_empty_view_is_current(app, mode)?;
    let mut packages: Vec<Package> = cache::load_packages(mode)
        .into_iter()
        .filter(|pkg| app.manager.allows(&pkg.backend))
        .collect();
    packages.sort_by_key(|pkg| pkg.name.to_lowercase());
    if let Some(limit) = limit {
        packages.truncate(limit);
    }
    print_packages(app, &packages, "package", "packages")?;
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
    ensure_cache(app, mode, refresh)?;
    ensure_empty_view_is_current(app, mode)?;
    // Matching is intentionally name-only: descriptions and repositories are
    // display data, not search keys. This mirrors the interactive picker.
    let needle = query.to_lowercase();
    let mut matches: Vec<(Package, String)> = cache::load_packages(mode)
        .into_iter()
        .filter(|pkg| app.manager.allows(&pkg.backend))
        .filter_map(|pkg| {
            let name = pkg.name.to_lowercase();
            name.contains(&needle).then_some((pkg, name))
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
    print_packages(app, &packages, "result", "results")?;
    Ok(if packages.is_empty() { 1 } else { 0 })
}

fn print_packages(app: &App, packages: &[Package], noun: &str, plural: &str) -> Result<()> {
    if app.opts.json {
        let json: Vec<JsonPackage> = packages.iter().map(JsonPackage::from).collect();
        app.out.print_json(&json)?;
        return Ok(());
    }
    for pkg in packages {
        crate::outln!("{}", pkg.display());
    }
    if !app.opts.quiet {
        eprintln!("{}", count_label(packages.len(), noun, plural));
    }
    Ok(())
}

pub fn cache_refresh(app: &App, modes: &[Mode]) -> Result<i32> {
    if app.opts.no_refresh {
        return Err(AppError::usage(
            "`fzpm cache refresh` cannot be combined with --no-refresh; remove --no-refresh to rebuild the cache",
        ));
    }
    let mut summary: BTreeMap<String, usize> = BTreeMap::new();
    let mut fresh: BTreeMap<String, usize> = BTreeMap::new();
    let mut stale: BTreeMap<String, bool> = BTreeMap::new();
    let mut metadata_stale: BTreeMap<String, bool> = BTreeMap::new();
    let mut total = 0usize;
    for mode in modes {
        let counts = refresh_and_cache(app, *mode, RefreshPolicy::Explicit)?;
        let is_stale = app.manager.is_stale(*mode);
        let metadata_was_stale = app.manager.metadata_is_stale(*mode);
        if is_stale {
            app.out.warn(format!(
                "the {} cache is stale because at least one backend did not refresh successfully; later list/search/picker runs will retry it",
                mode.name()
            ));
        }
        if metadata_was_stale {
            let rows = if *mode == Mode::Updates {
                "updates"
            } else {
                "packages or updates"
            };
            app.out.warn(format!(
                "the {} cache used metadata that was not refreshed successfully (a privileged refresh was skipped or failed, or a rootless refresh fell back to local data); its rows may miss {rows}",
                mode.name()
            ));
        }
        summary.insert(mode.name().to_string(), counts.total);
        fresh.insert(mode.name().to_string(), counts.fresh);
        stale.insert(mode.name().to_string(), is_stale);
        metadata_stale.insert(mode.name().to_string(), metadata_was_stale);
        total += counts.total;
    }
    if app.opts.json {
        #[derive(Serialize)]
        struct CacheSummary {
            modes: BTreeMap<String, usize>,
            total: usize,
            fresh: BTreeMap<String, usize>,
            stale: BTreeMap<String, bool>,
            metadata_stale: BTreeMap<String, bool>,
        }
        app.out.print_json(&CacheSummary {
            modes: summary,
            total,
            fresh,
            stale,
            metadata_stale,
        })?;
    }
    Ok(0)
}

#[derive(Serialize)]
struct ModeInfo {
    mode: String,
    count: usize,
    updated_at: Option<i64>,
    updated: Option<String>,
    age_seconds: Option<i64>,
    stale: bool,
    backends: Vec<BackendStat>,
}

pub fn cache_info(app: &App) -> Result<i32> {
    let mut infos = Vec::new();
    for mode in Mode::all() {
        let meta = cache::load_meta(mode);
        infos.push(ModeInfo {
            mode: mode.name().to_string(),
            count: meta.as_ref().map(|meta| meta.count).unwrap_or(0),
            updated_at: meta.as_ref().map(|meta| meta.updated_at),
            updated: meta.as_ref().map(|meta| format_timestamp(meta.updated_at)),
            age_seconds: cache::cache_age_seconds(mode),
            stale: app.manager.is_stale(mode),
            backends: meta.map(|meta| meta.backends).unwrap_or_default(),
        });
    }
    if app.opts.json {
        app.out.print_json(&infos)?;
        return Ok(0);
    }
    crate::outln!("fzpm cache: {}", cache::root().display());
    for info in &infos {
        let age = match info.age_seconds {
            Some(seconds) => format!("{seconds}s ago"),
            None => "never".to_string(),
        };
        let stale = if info.stale { "  [stale]" } else { "" };
        crate::outln!(
            "  {:<10} {:>15}   updated {:<24} ({}){}",
            info.mode,
            count_label(info.count, "package", "packages"),
            info.updated.as_deref().unwrap_or("-"),
            age,
            stale
        );
        for backend in &info.backends {
            let status = match &backend.error {
                Some(err) => format!("error: {}", truncate(err, 80)),
                None => count_label(backend.count, "package", "packages"),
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
    Ok(0)
}

pub fn cache_clear(app: &App) -> Result<i32> {
    cache::clear()?;
    if app.opts.json {
        #[derive(Serialize)]
        struct Cleared {
            cleared: bool,
            cache: String,
        }
        app.out.print_json(&Cleared {
            cleared: true,
            cache: cache::root().display().to_string(),
        })?;
    } else {
        app.out.info("Cache cleared.");
    }
    Ok(0)
}

pub fn cache_path(app: &App) -> Result<i32> {
    let path = cache::root().display().to_string();
    if app.opts.json {
        #[derive(Serialize)]
        struct PathJson {
            path: String,
        }
        app.out.print_json(&PathJson { path })?;
    } else {
        crate::outln!("{path}");
    }
    Ok(0)
}
