// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{HashMap, HashSet};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::backend::{Manager, RefreshMsg};
use crate::cache::{self, Mode};
use crate::cancel::CancelToken;
use crate::model::{BackendId, BackendStat, Package};

use super::PickOutcome;
use super::reload::post_reload;
use super::signals::SigintGuard;

#[derive(Default)]
pub(super) struct WriterOutcome {
    pub(super) packages: HashMap<String, Package>,
    pub(super) stats: Vec<BackendStat>,
    pub(super) errors: Vec<String>,
    pub(super) wrote_cache: bool,
}

/// Everything the background refresh writer needs to stream results, append
/// preview records, persist the cache and reload fzf.
pub(super) struct RefreshWriter {
    pub(super) initial: Option<BufWriter<std::process::ChildStdin>>,
    pub(super) pipe_open: bool,
    pub(super) cached_keys: HashSet<String>,
    pub(super) cached_lines: Vec<String>,
    pub(super) session_file: std::fs::File,
    pub(super) snapshot_path: PathBuf,
    pub(super) socket_path: Option<PathBuf>,
    pub(super) mode: Mode,
    pub(super) show_all: bool,
    /// The same manager that built the initial list; its predicate decides
    /// which refreshed rows are visible.
    pub(super) manager: Manager,
    /// Whether the filtered initial list already shows the synthetic ALL row.
    pub(super) all_initial: bool,
    pub(super) do_refresh: bool,
    /// The snapshot predates an action that started a command. This is intentionally not
    /// view-aware: incomplete coverage from another backend must not discard
    /// a failed backend's otherwise current rows.
    pub(super) cache_generation_stale: bool,
    pub(super) generation: String,
    pub(super) done: Arc<AtomicBool>,
    pub(super) closed: Arc<AtomicBool>,
    pub(super) cancel: CancelToken,
    /// Held from before the backend threads start until the refresh and cache
    /// write finish, so `cache clear` cannot interleave with either.
    pub(super) _root_lock: Option<cache::RootLock>,
}

pub(super) fn spawn_refresh_writer(
    rx: mpsc::Receiver<RefreshMsg>,
    context: RefreshWriter,
) -> thread::JoinHandle<WriterOutcome> {
    thread::spawn(move || write_refresh_stream(rx, context))
}

/// Stream-side state for one refresh: the fzf stdin writer and the rows that
/// have already been shown.
struct StreamState {
    writer: BufWriter<std::process::ChildStdin>,
    seen: HashSet<String>,
    displayed: HashSet<String>,
    all_line: String,
    all_displayed: bool,
    pipe_open: bool,
}

impl StreamState {
    fn new(context: &mut RefreshWriter) -> Self {
        let writer = context
            .initial
            .take()
            .expect("initial writer is present while the refresh runs");
        let seen = std::mem::take(&mut context.cached_keys);
        let mut displayed: HashSet<String> = context.cached_lines.drain(..).collect();
        let all_line = Package::all_marker().index_line();
        // `all_initial` is based on the filtered list actually written to fzf,
        // not the unfiltered cache rows used for change detection.
        let all_displayed = context.all_initial;
        if all_displayed {
            displayed.insert(all_line.clone());
        }
        Self {
            writer,
            seen,
            displayed,
            all_line,
            all_displayed,
            pipe_open: context.pipe_open,
        }
    }

    fn package(
        &mut self,
        pkg: Package,
        outcome: &mut WriterOutcome,
        session_file: &mut std::fs::File,
        show_all: bool,
    ) {
        // The initial list only carries ALL when it already had cached update
        // rows. Stream the marker ahead of the first fresh row otherwise, so
        // the live/append-only list still offers it.
        if show_all && !self.all_displayed {
            if self.pipe_open && writeln!(self.writer, "{}", self.all_line).is_err() {
                self.pipe_open = false;
            }
            self.displayed.insert(self.all_line.clone());
            self.all_displayed = true;
        }
        // Always keep the freshest record for previews.
        let _ = cache::append_session(session_file, &pkg);
        if self.seen.insert(pkg.key.clone())
            && self.pipe_open
            && writeln!(self.writer, "{}", pkg.index_line()).is_err()
        {
            self.pipe_open = false;
        }
        self.displayed.insert(pkg.index_line());
        outcome.packages.insert(pkg.key.clone(), pkg);
    }

    fn finish(mut self) -> HashSet<String> {
        let _ = self.writer.flush();
        drop(self.writer);
        self.displayed
    }
}

/// Record one backend `Done` message, including its freshness statistic.
fn record_backend_stat(
    context: &RefreshWriter,
    root_refresh_required: &HashSet<String>,
    backend: BackendId,
    count: usize,
    error: Option<String>,
    duration_ms: u64,
    outcome: &mut WriterOutcome,
) {
    if let Some(err) = &error {
        outcome.errors.push(format!(
            "{}: {}",
            backend.label(),
            crate::util::one_line(err)
        ));
    }
    let backend_name = backend.as_str().to_string();
    let backend_note = context.manager.metadata_note(&backend, context.mode);
    let metadata_failed = context.manager.metadata_failed(&backend, context.mode);
    let needs_root_refresh = root_refresh_required.contains(&backend_name);
    outcome
        .stats
        .push(crate::stat::build_stat(crate::stat::StatInput {
            backend,
            count,
            duration_ms,
            error,
            note: backend_note,
            metadata_failed,
            needs_root_refresh,
            root_refreshed: false,
        }));
}

/// Persist the refreshed rows and, when the displayed list has to shrink,
/// replace fzf's input with the authoritative snapshot.
fn persist_and_reload(
    context: &RefreshWriter,
    outcome: &mut WriterOutcome,
    displayed: &HashSet<String>,
) {
    let mut packages: Vec<Package> = outcome.packages.values().cloned().collect();
    // Preserve the previous snapshot for backends that failed, so a transient
    // network problem does not wipe their cached data. Do not do that for a
    // stale update cache: its rows predate an action that started a command
    // and would keep showing updates that are gone.
    let failed: HashSet<String> = outcome
        .stats
        .iter()
        .filter(|stat| stat.error.is_some())
        .map(|stat| stat.backend.clone())
        .collect();
    let keep_old =
        !failed.is_empty() && !(context.cache_generation_stale && context.mode == Mode::Updates);
    let write = cache::write_refreshed(
        context.mode,
        std::mem::take(&mut packages),
        &failed,
        keep_old,
        |pkg| !context.manager.allows(&pkg.backend),
        &outcome.stats,
        &context.generation,
    );
    let packages = match write {
        Ok(refreshed) => {
            outcome.wrote_cache = true;
            // Another writer may have replaced the cache immediately after our
            // write. Reload the coherent snapshot so the fzf reload matches
            // what the cache now contains.
            match cache::load_coherent(context.mode) {
                Ok(Some(snapshot)) => snapshot.packages,
                Ok(None) => refreshed.packages,
                Err(err) => {
                    outcome.errors.push(format!("cache reload: {err}"));
                    refreshed.packages
                }
            }
        }
        Err(err) => {
            outcome.errors.push(format!("cache write: {err}"));
            outcome.packages.values().cloned().collect()
        }
    };
    // Rows from disabled or unavailable backends may be kept in the cache, but
    // they must not enter the list fzf reloads.
    let visible: Vec<Package> = packages
        .iter()
        .filter(|pkg| context.manager.allows(&pkg.backend))
        .cloned()
        .collect();

    // The streamed list can only grow, so rows that disappeared from the fresh
    // snapshot (for example packages we just updated) would stay visible
    // forever. Replace fzf's input with the authoritative snapshot when that
    // happened. Only reload data built under the current generation.
    let lines = cache::snapshot_lines(&visible, context.show_all);
    let fresh: HashSet<&str> = lines.iter().map(String::as_str).collect();
    let shown: HashSet<&str> = displayed.iter().map(String::as_str).collect();
    if fresh != shown
        && !context.closed.load(Ordering::SeqCst)
        && cache::generation() == context.generation
    {
        match cache::write_snapshot(&context.snapshot_path, &lines) {
            Ok(()) => {
                if let Some(socket) = &context.socket_path {
                    let _ = post_reload(socket);
                }
                // fzf may have exited while we were writing. Nothing can
                // consume the snapshot then, so do not leave it behind for the
                // age-based pruner.
                if context.closed.load(Ordering::SeqCst) {
                    let _ = std::fs::remove_file(&context.snapshot_path);
                }
            }
            Err(err) => outcome.errors.push(format!("snapshot write: {err}")),
        }
    }
}

fn write_refresh_stream(
    rx: mpsc::Receiver<RefreshMsg>,
    mut context: RefreshWriter,
) -> WriterOutcome {
    let mut outcome = WriterOutcome::default();
    let mut stream = StreamState::new(&mut context);
    // A picker refresh never runs privileged metadata refreshes, so backends
    // whose freshness depends on `root_refresh` keep a stale statistic.
    let root_refresh_required: HashSet<String> = context
        .manager
        .root_refreshes(context.mode)
        .into_iter()
        .map(|request| request.backend.as_str().to_string())
        .collect();

    while let Ok(msg) = rx.recv() {
        match msg {
            RefreshMsg::Package(pkg) => stream.package(
                pkg,
                &mut outcome,
                &mut context.session_file,
                context.show_all,
            ),
            RefreshMsg::Done {
                backend,
                count,
                error,
                duration_ms,
            } => {
                // A cancelled refresh is expected to report killed commands;
                // the caller already warns that the refresh did not finish.
                if context.cancel.is_cancelled() {
                    continue;
                }
                record_backend_stat(
                    &context,
                    &root_refresh_required,
                    backend,
                    count,
                    error,
                    duration_ms,
                    &mut outcome,
                );
            }
            RefreshMsg::AllDone => break,
        }
    }
    let displayed = stream.finish();

    if context.do_refresh && !context.cancel.is_cancelled() {
        persist_and_reload(&context, &mut outcome, &displayed);
    }
    context.done.store(true, Ordering::SeqCst);
    outcome
}

pub(super) fn writer_if_done(
    done: &AtomicBool,
    writer: thread::JoinHandle<WriterOutcome>,
) -> Option<WriterOutcome> {
    done.load(Ordering::SeqCst)
        .then(|| writer.join().unwrap_or_default())
}

pub(super) fn cancelled_outcome(outcome: Option<WriterOutcome>) -> PickOutcome {
    let outcome = outcome.unwrap_or_default();
    PickOutcome {
        selected_keys: Vec::new(),
        cancelled: true,
        all_selected: false,
        errors: outcome.errors,
        packages: outcome.packages,
        cache_written: outcome.wrote_cache,
    }
}

pub(super) fn await_writer(
    done: &AtomicBool,
    writer: thread::JoinHandle<WriterOutcome>,
    timeout_secs: u64,
    cancel: &CancelToken,
) -> WriterOutcome {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(timeout_secs) {
        if done.load(Ordering::SeqCst) {
            return writer.join().unwrap_or_default();
        }
        if SigintGuard::interrupted() {
            // A Ctrl+C during the post-picker wait must stop the refresh and
            // run the normal cleanup rather than kill fzpm and leave its
            // session and snapshot files behind.
            cancel.cancel();
            return writer.join().unwrap_or_default();
        }
        thread::sleep(Duration::from_millis(10));
    }
    // The refresh missed its deadline. Kill its child processes before the
    // caller starts the package manager, otherwise both operations share the
    // mirror. Joining is quick once the children have been signalled.
    cancel.cancel();
    writer.join().unwrap_or_default()
}
