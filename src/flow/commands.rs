// SPDX-License-Identifier: GPL-2.0-only

//! Non-interactive commands: `list`, `search` and `cache`.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::cache::{self, Mode};
use crate::error::{AppError, Result};
use crate::model::{BackendStat, Package};
use crate::util::{count_label, format_timestamp, one_line, truncate};

use super::refresh::{no_backend_error, no_cache_error, refresh_and_cache};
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
    if explicit && app.opts.dry_run {
        return Err(AppError::usage(
            "`--refresh` cannot be combined with --dry-run; remove --dry-run to rebuild the cache",
        ));
    }
    let usable = super::cache_is_usable(app, mode);
    if !explicit && usable && !app.manager.is_stale(mode) {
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
    if let Some(snapshot) = cache::load_coherent(mode) {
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
    cache::load_coherent(mode)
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
    if super::visible_index(app, mode).is_empty()
        && let Some(err) = super::stale_empty_view_error(app, mode)
    {
        return Err(err);
    }
    Ok(())
}

/// A non-empty view can still be built from metadata that was not refreshed.
/// Surface it instead of presenting the rows as a complete current answer.
fn warn_stale_view(app: &App, mode: Mode) {
    if super::visible_index(app, mode).is_empty() {
        return;
    }
    if app.manager.is_stale(mode) {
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
}

pub fn list(app: &App, kind: ListKind, refresh: bool, limit: Option<usize>) -> Result<i32> {
    let _root_lock = cache::RootLock::acquire(false);
    let mode = kind.mode();
    super::warn_unavailable_backends(app);
    ensure_cache(app, mode, refresh)?;
    ensure_empty_view_is_current(app, mode)?;
    warn_stale_view(app, mode);
    let mut packages: Vec<Package> = coherent_packages(app, mode)?
        .into_iter()
        .filter(|pkg| app.manager.allows(&pkg.backend))
        .collect();
    packages.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.backend.cmp(&b.backend))
            .then_with(|| a.repo.cmp(&b.repo))
            .then_with(|| a.version.cmp(&b.version))
    });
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
    let _root_lock = cache::RootLock::acquire(false);
    let mode = kind.mode();
    super::warn_unavailable_backends(app);
    ensure_cache(app, mode, refresh)?;
    ensure_empty_view_is_current(app, mode)?;
    warn_stale_view(app, mode);
    // Matching is intentionally name-only: descriptions and repositories are
    // display data, not search keys. This mirrors the interactive picker.
    let needle = query.to_lowercase();
    let mut matches: Vec<(Package, String)> = coherent_packages(app, mode)?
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
            .then_with(|| a.version.cmp(&b.version))
    });
    let mut packages: Vec<Package> = matches.into_iter().map(|(pkg, _)| pkg).collect();
    let matched = packages.len();
    if let Some(limit) = limit {
        packages.truncate(limit);
    }
    print_packages(app, &packages, "result", "results")?;
    Ok(if matched == 0 { 1 } else { 0 })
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
    if app.opts.dry_run {
        return Err(AppError::usage(
            "`fzpm cache refresh` cannot be combined with --dry-run; remove --dry-run to rebuild the cache",
        ));
    }
    super::warn_unavailable_backends(app);
    // Hold the root lock across every requested mode so a concurrent clear
    // cannot delete a mode between rebuilds.
    let _root_lock = cache::RootLock::acquire(false);
    let mut summary: BTreeMap<String, usize> = BTreeMap::new();
    let mut refreshed: BTreeMap<String, usize> = BTreeMap::new();
    let mut stale: BTreeMap<String, bool> = BTreeMap::new();
    let mut metadata_stale: BTreeMap<String, bool> = BTreeMap::new();
    let mut total = 0usize;
    let mut any_backend_succeeded = false;
    for mode in modes {
        let counts = refresh_and_cache(app, *mode, RefreshPolicy::Explicit)?;
        let is_stale = app.manager.is_stale(*mode);
        let metadata_was_stale = app.manager.metadata_is_stale(*mode);
        if let Some(meta) = cache::load_meta(*mode) {
            any_backend_succeeded |= app.manager.ids().iter().any(|id| {
                meta.backends
                    .iter()
                    .any(|stat| stat.backend == id.as_str() && stat.is_fresh())
            });
        }
        if is_stale {
            app.out.warn(format!(
                "the {} cache is stale because it predates an action that started a command or at least one backend did not refresh successfully; later list/search/picker runs will retry it",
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
        refreshed.insert(mode.name().to_string(), counts.fresh);
        stale.insert(mode.name().to_string(), is_stale);
        metadata_stale.insert(mode.name().to_string(), metadata_was_stale);
        total += counts.total;
    }
    let failure =
        (!any_backend_succeeded).then(|| "no enabled backend refreshed successfully".to_string());
    if app.opts.json {
        #[derive(Serialize)]
        struct CacheSummary {
            success: bool,
            error: Option<String>,
            modes: BTreeMap<String, usize>,
            total: usize,
            /// Rows listed by the backends that actually ran. This is not a
            /// freshness claim; `stale` and `metadata_stale` carry that.
            refreshed: BTreeMap<String, usize>,
            stale: BTreeMap<String, bool>,
            metadata_stale: BTreeMap<String, bool>,
        }
        app.out.print_json(&CacheSummary {
            success: failure.is_none(),
            error: failure.clone(),
            modes: summary,
            total,
            refreshed,
            stale,
            metadata_stale,
        })?;
    }
    if let Some(failure) = failure {
        app.out.error(failure);
        return Ok(1);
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
    metadata_stale: bool,
    coherent: bool,
    missing: bool,
    backends: Vec<BackendStat>,
}

pub fn cache_info(app: &App) -> Result<i32> {
    let _root_lock = cache::RootLock::acquire(false);
    super::warn_unavailable_backends(app);
    let view_filtered = app.manager.config.enabled.is_some();
    let view_ids = app.manager.ids();
    let no_view_backend = view_filtered && view_ids.is_empty();
    let mut infos = Vec::new();
    for mode in Mode::all() {
        let report = cache::snapshot_report(mode);
        let meta = report.meta.as_ref();
        let mut backends = meta.map(|meta| meta.backends.clone()).unwrap_or_default();
        if view_filtered {
            backends.retain(|stat| view_ids.iter().any(|id| id.as_str() == stat.backend));
        }
        backends.sort_by(|a, b| a.backend.cmp(&b.backend));
        let view_empty = view_filtered && meta.is_some() && backends.is_empty();
        let count = if view_filtered {
            backends.iter().map(|stat| stat.count).sum()
        } else {
            meta.map(|meta| meta.count).unwrap_or(0)
        };
        let updated_at = if view_empty {
            None
        } else {
            meta.map(|meta| meta.updated_at)
        };
        infos.push(ModeInfo {
            mode: mode.name().to_string(),
            count,
            updated_at,
            updated: updated_at.map(format_timestamp),
            age_seconds: if view_empty {
                None
            } else {
                updated_at.map(cache::meta_age_seconds)
            },
            stale: no_view_backend
                || (report.has_data && !report.coherent)
                || app.manager.is_stale_report_deep(&report),
            metadata_stale: meta.is_some_and(|meta| app.manager.metadata_is_stale_in(meta)),
            coherent: report.coherent,
            missing: !report.has_data || view_empty,
            backends,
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
        let marker = if info.missing {
            "  [missing]"
        } else if !info.coherent {
            "  [incoherent]"
        } else if info.stale {
            "  [stale]"
        } else if info.metadata_stale {
            "  [stale metadata]"
        } else {
            ""
        };
        crate::outln!(
            "  {:<10} {:>15}   updated {:<24} ({}){}",
            info.mode,
            count_label(info.count, "package", "packages"),
            info.updated.as_deref().unwrap_or("-"),
            age,
            marker
        );
        for backend in &info.backends {
            let status = match &backend.error {
                Some(err) if backend.count > 0 => format!(
                    "{} (cached), error: {}",
                    count_label(backend.count, "package", "packages"),
                    truncate(&one_line(err), 80)
                ),
                Some(err) => format!("error: {}", truncate(&one_line(err), 80)),
                None => count_label(backend.count, "package", "packages"),
            };
            let note = backend
                .note
                .as_ref()
                .map(|note| format!(" — {}", one_line(note)))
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
    let path = cache::root().display().to_string();
    if app.opts.dry_run {
        cache::clear_check()?;
        if app.opts.json {
            #[derive(Serialize)]
            struct Cleared {
                cleared: bool,
                dry_run: bool,
                removed: usize,
                path: String,
                error: Option<String>,
            }
            app.out.print_json(&Cleared {
                cleared: false,
                dry_run: true,
                removed: 0,
                path,
                error: None,
            })?;
        } else {
            app.out
                .essential("Cache would be cleared. Nothing was deleted.");
        }
        return Ok(0);
    }
    let outcome = cache::clear()?;
    let error = (!outcome.failures.is_empty()).then(|| outcome.failures.join("; "));
    if app.opts.json {
        #[derive(Serialize)]
        struct Cleared {
            cleared: bool,
            dry_run: bool,
            removed: usize,
            path: String,
            error: Option<String>,
        }
        app.out.print_json(&Cleared {
            cleared: outcome.removed > 0,
            dry_run: false,
            removed: outcome.removed,
            path,
            error: error.clone(),
        })?;
    } else if let Some(error) = &error {
        app.out.warn(format!(
            "cache partially cleared ({} removed): {error}",
            outcome.removed
        ));
    } else {
        // Human output stays idempotent; the JSON `cleared`/`removed` fields
        // tell automation whether anything was actually deleted.
        app.out.essential("Cache cleared.");
    }
    Ok(i32::from(error.is_some()))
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
