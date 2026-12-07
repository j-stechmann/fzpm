// SPDX-License-Identifier: GPL-2.0-only

use std::collections::BTreeMap;

use serde::Serialize;

use crate::cache::{self, Mode};
use crate::error::{AppError, Result};
use crate::flow::{App, warn_unavailable_backends};
use crate::model::{BackendId, BackendStat};
use crate::util::{count_label, format_timestamp, one_line, truncate};

use super::super::RefreshPolicy;
use super::super::refresh::refresh_and_cache;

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
    warn_unavailable_backends(app);
    // Hold the root lock across every requested mode so a concurrent clear
    // cannot delete a mode between rebuilds. Warn and continue unlocked when
    // the filesystem does not support the lock.
    let _root_lock = match cache::RootLock::acquire(false) {
        Ok(lock) => Some(lock),
        Err(err) => {
            app.out.warn(format!(
                "could not acquire the fzpm cache lock ({err}); refreshing without it"
            ));
            None
        }
    };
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
            any_backend_succeeded |= crate::stat::CacheHealth::from_meta(&meta)
                .any_backend_succeeded(&app.manager.ids());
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

fn mode_info(
    mode: Mode,
    view_filtered: bool,
    view_ids: &[BackendId],
    no_view_backend: bool,
) -> ModeInfo {
    let report = cache::Snapshot::read(mode, cache::Validation::Records);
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
    let health = crate::stat::CacheHealth::from_snapshot(&report);
    ModeInfo {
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
            || health.is_stale_for(view_ids),
        metadata_stale: health.any_metadata_stale(view_ids),
        coherent: report.coherent,
        missing: !report.has_data || view_empty,
        backends,
    }
}

fn mode_line(info: &ModeInfo) -> String {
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
    format!(
        "  {:<10} {:>15}   updated {:<24} ({}){}",
        info.mode,
        count_label(info.count, "package", "packages"),
        info.updated.as_deref().unwrap_or("-"),
        age,
        marker
    )
}

fn backend_line(backend: &BackendStat) -> String {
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
    format!(
        "      {:<10} {} ({} ms){}",
        backend.backend, status, backend.duration_ms, note
    )
}

fn render_cache_info(app: &App, infos: &[ModeInfo]) {
    app.out
        .essential(format!("fzpm cache: {}", cache::root().display()));
    for info in infos {
        app.out.essential(mode_line(info));
        for backend in &info.backends {
            app.out.essential(backend_line(backend));
        }
    }
}

pub fn cache_info(app: &App) -> Result<i32> {
    let _root_lock = match cache::RootLock::acquire(false) {
        Ok(lock) => Some(lock),
        Err(err) => {
            app.out.warn(format!(
                "could not acquire the fzpm cache lock ({err}); reading without it"
            ));
            None
        }
    };
    warn_unavailable_backends(app);
    let view_filtered = app.manager.config.global.enabled.is_some();
    let view_ids = app.manager.ids();
    let no_view_backend = view_filtered && view_ids.is_empty();
    let infos: Vec<ModeInfo> = Mode::all()
        .into_iter()
        .map(|mode| mode_info(mode, view_filtered, &view_ids, no_view_backend))
        .collect();
    if app.opts.json {
        app.out.print_json(&infos)?;
        return Ok(0);
    }
    render_cache_info(app, &infos);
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
        app.out.essential(&path);
    }
    Ok(0)
}
