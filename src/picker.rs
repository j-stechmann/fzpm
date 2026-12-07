// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
#[cfg(unix)]
use std::sync::atomic::AtomicI32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::backend::{Manager, RefreshMsg};
use crate::cache::{self, Mode};
use crate::cancel::CancelToken;
use crate::error::{AppError, Result};
use crate::model::{BackendStat, Package};
use crate::util::{cache_root, color_enabled, pad, shell_quote};

pub struct PickerOptions {
    pub mode: Mode,
    pub show_all: bool,
    pub refresh: bool,
    pub refresh_timeout: u64,
}

pub struct PickOutcome {
    pub selected_keys: Vec<String>,
    pub cancelled: bool,
    pub all_selected: bool,
    pub errors: Vec<String>,
    /// Packages produced by the live refresh, keyed by cache key.
    pub packages: HashMap<String, Package>,
    pub cache_written: bool,
}

#[derive(Default)]
struct WriterOutcome {
    packages: HashMap<String, Package>,
    stats: Vec<BackendStat>,
    errors: Vec<String>,
    wrote_cache: bool,
}

/// Everything the background refresh writer needs to stream results, append
/// preview records, persist the cache and reload fzf.
struct RefreshWriter {
    initial: Option<BufWriter<std::process::ChildStdin>>,
    pipe_open: bool,
    cached_keys: HashSet<String>,
    cached_lines: Vec<String>,
    session_file: std::fs::File,
    snapshot_path: PathBuf,
    socket_path: Option<PathBuf>,
    mode: Mode,
    show_all: bool,
    /// The same manager that built the initial list; its predicate decides
    /// which refreshed rows are visible.
    manager: Manager,
    /// Whether the filtered initial list already shows the synthetic ALL row.
    all_initial: bool,
    do_refresh: bool,
    /// The snapshot predates an action that started a command. This is intentionally not
    /// view-aware: incomplete coverage from another backend must not discard
    /// a failed backend's otherwise current rows.
    cache_generation_stale: bool,
    generation: String,
    done: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    cancel: CancelToken,
    /// Held from before the backend threads start until the refresh and cache
    /// write finish, so `cache clear` cannot interleave with either.
    _root_lock: Option<cache::RootLock>,
}

fn fzf_binary() -> String {
    std::env::var("FZPM_FZF_CMD").unwrap_or_else(|_| "fzf".to_string())
}

/// A per-process Unix socket for fzf's `--listen` server. We use it to replace
/// the streamed list with an authoritative snapshot once the refresh finishes.
/// `None` when the platform or a very long cache path makes it unusable; the
/// picker then falls back to append-only streaming.
#[cfg(unix)]
fn reload_socket() -> Option<PathBuf> {
    let candidates = [
        cache::root().join(format!("picker-{}.sock", std::process::id())),
        std::env::temp_dir().join(format!("fzpm-{}.sock", std::process::id())),
    ];
    candidates
        .into_iter()
        .find(|path| path.as_os_str().len() < 100)
}

#[cfg(not(unix))]
fn reload_socket() -> Option<PathBuf> {
    None
}

/// Ask the running fzf process to replace its list with `$FZPM_RELOAD_FILE`.
/// `reload-sync` keeps the current list visible until the snapshot has been
/// read, and `--id-nth` lets fzf carry multi-selections across the swap.
fn post_reload(socket: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Read;
        use std::os::unix::net::UnixStream;

        const ACTION: &str = "reload-sync(cat \"$FZPM_RELOAD_FILE\")";
        let mut stream = UnixStream::connect(socket)?;
        stream.set_write_timeout(Some(Duration::from_millis(500)))?;
        stream.set_read_timeout(Some(Duration::from_millis(500)))?;
        write!(
            stream,
            "POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n{}",
            ACTION.len(),
            ACTION
        )?;
        stream.flush()?;
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        if response.starts_with("HTTP/1.1 200") {
            Ok(())
        } else {
            Err(std::io::Error::other(
                "fzf did not accept the reload request",
            ))
        }
    }
    #[cfg(not(unix))]
    {
        let _ = socket;
        Err(std::io::Error::other(
            "reload is not supported on this platform",
        ))
    }
}

/// Removes the reload snapshot and fzf's listen socket when the picker exits,
/// including on cancellation and error paths.
struct PickerCleanup {
    snapshot: PathBuf,
    socket: Option<PathBuf>,
    session: Option<PathBuf>,
}

impl PickerCleanup {
    /// Remove the temporary files now. Idempotent, so `Drop` can call it after
    /// an explicit call on the paths that must finish cleanup while the SIGINT
    /// guard is still installed.
    fn remove_files(&mut self) {
        let _ = std::fs::remove_file(&self.snapshot);
        if let Some(socket) = &self.socket {
            let _ = std::fs::remove_file(socket);
        }
        if let Some(session) = &self.session {
            let _ = std::fs::remove_file(session);
        }
    }
}

impl Drop for PickerCleanup {
    fn drop(&mut self) {
        self.remove_files();
    }
}

#[cfg(unix)]
static PICKER_INTERRUPTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
static PICKER_FZF_PID: AtomicI32 = AtomicI32::new(0);

#[cfg(unix)]
extern "C" fn handle_picker_sigint(_signal: libc::c_int) {
    // Only async-signal-safe operations are allowed here. The main thread
    // notices the flag after fzf exits and runs the normal cleanup path.
    PICKER_INTERRUPTED.store(true, Ordering::SeqCst);
    // fzf normally consumes Ctrl+C as a key (it disables ISIG), so a plain
    // terminal Ctrl+C makes fzf exit 130 without signalling fzpm. Forwarding
    // here covers the remaining cases: a supervisor or wrapper that sends
    // SIGINT only to fzpm, a process-group SIGINT, or a signal that lands
    // while fzf has restored the terminal during shutdown.
    let pid = PICKER_FZF_PID.load(Ordering::SeqCst);
    if pid > 0 {
        // SAFETY: `kill` is async-signal-safe, and the pid is the fzf child
        // registered by this picker.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGINT);
        }
    }
}

/// Temporarily keeps SIGINT from killing `fzpm` while the picker or its
/// background refresh is active.
///
/// fzf disables ISIG, so a normal terminal Ctrl+C is read by fzf as a key and
/// fzf exits 130 without signalling fzpm; that case already runs the normal
/// `code == 130` cleanup. This guard additionally keeps fzpm alive when a
/// SIGINT is delivered to the process group or directly to fzpm (a wrapper, a
/// supervisor, or the signal landing while fzf restores the terminal), so the
/// refresh is cancelled and the session file removed before exiting 130.
#[cfg(unix)]
struct SigintGuard {
    previous: libc::sigaction,
}

#[cfg(unix)]
impl SigintGuard {
    fn install() -> Option<Self> {
        PICKER_INTERRUPTED.store(false, Ordering::SeqCst);
        PICKER_FZF_PID.store(0, Ordering::SeqCst);
        // SAFETY: `sigaction` only reads the initialized action and writes the
        // previous disposition into `previous`. The handler is a plain
        // `extern "C"` function and only touches an atomic.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = handle_picker_sigint as *const () as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            let mut previous: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(libc::SIGINT, &action, &mut previous) != 0 {
                return None;
            }
            Some(Self { previous })
        }
    }

    fn interrupted() -> bool {
        PICKER_INTERRUPTED.load(Ordering::SeqCst)
    }
}

#[cfg(unix)]
impl Drop for SigintGuard {
    fn drop(&mut self) {
        // SAFETY: `previous` was filled by the successful `sigaction` call in
        // `install`; the null old-action pointer asks the kernel to ignore the
        // result.
        unsafe {
            libc::sigaction(libc::SIGINT, &self.previous, std::ptr::null_mut());
        }
    }
}

#[cfg(not(unix))]
struct SigintGuard;

#[cfg(not(unix))]
impl SigintGuard {
    fn install() -> Option<Self> {
        None
    }

    fn interrupted() -> bool {
        false
    }
}

/// Makes the picker SIGINT handler able to forward a direct signal to fzf.
#[cfg(unix)]
struct FzfSignalTarget;

#[cfg(unix)]
impl FzfSignalTarget {
    fn register(pid: u32) -> Self {
        PICKER_FZF_PID.store(pid as i32, Ordering::SeqCst);
        Self
    }

    fn disarm(&self) {
        PICKER_FZF_PID.store(0, Ordering::SeqCst);
    }
}

#[cfg(unix)]
impl Drop for FzfSignalTarget {
    fn drop(&mut self) {
        self.disarm();
    }
}

#[cfg(not(unix))]
struct FzfSignalTarget;

#[cfg(not(unix))]
impl FzfSignalTarget {
    fn register(_pid: u32) -> Self {
        Self
    }

    fn disarm(&self) {}
}

pub fn pick(
    manager: &Manager,
    options: &PickerOptions,
    cached_all: Vec<cache::IndexEntry>,
) -> Result<PickOutcome> {
    // Hold the shared root lock for the whole interactive session so
    // `cache clear` treats an open picker as in use (and fails immediately).
    let _picker_root_lock = match cache::RootLock::acquire(false) {
        Ok(lock) => Some(lock),
        Err(err) => {
            eprintln!(
                "warning: could not acquire the fzpm cache lock ({err}); continuing without it"
            );
            None
        }
    };
    // The caller already validated and filtered this index through the same
    // manager visibility predicate.

    let cache_generation_stale = cache::generation_is_stale(options.mode);
    let generation = cache::generation();
    let snapshot_path = cache::snapshot_path();
    let socket_path = reload_socket();

    // A SIGINT delivered to fzpm (process group, direct signal, or a wrapper)
    // must not kill it before the picker and its temporary files are cleaned
    // up. Install the guard before `cleanup` is declared so that, when both are
    // dropped implicitly, `cleanup` runs first and the handler is restored
    // last.
    let sigint = SigintGuard::install();

    let mut cleanup = PickerCleanup {
        snapshot: snapshot_path.clone(),
        socket: socket_path.clone(),
        session: None,
    };

    let (session_file_path, session_file) = cache::create_session_file()?;
    cleanup.session = Some(session_file_path.clone());
    let session_index = session_file_path.to_string_lossy().to_string();
    cache::prune_snapshots();

    let mut command = picker_command(
        manager,
        options,
        socket_path.as_deref(),
        &snapshot_path,
        &session_index,
    );
    let mut child = command.spawn().map_err(|e| {
        AppError::new(format!(
            "failed to launch fzf ({}): {e}. Install fzf or pass package names directly.",
            fzf_binary()
        ))
    })?;
    let fzf_signal = FzfSignalTarget::register(child.id());

    if SigintGuard::interrupted() {
        // Ctrl+C arrived between installing the handler and starting fzf. Stop
        // the just-started picker and take the normal cancellation cleanup.
        // Disarm the forwarding target before reaping fzf: once it is reaped
        // its pid may be reused, and the handler must not signal that process.
        fzf_signal.disarm();
        let _ = child.kill();
        let _ = child.wait();
        cache::remove_session_file(&session_file_path);
        return Ok(cancelled_outcome(None));
    }

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| AppError::new("fzf stdin unavailable"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::new("fzf stdout unavailable"))?;

    // Send the pre-built snapshot before starting the backend refreshes. fzf
    // can ingest the full cached list without competing with package-manager
    // parsing/network work, which keeps the initial view complete and snappy.
    let (initial, pipe_open, all_initial) =
        write_initial_list(stdin, &cached_all, options.show_all);

    let root_lock = if options.refresh {
        match cache::RootLock::acquire(false) {
            Ok(lock) => Some(lock),
            Err(err) => {
                eprintln!(
                    "warning: could not acquire the fzpm cache lock ({err}); continuing without it"
                );
                None
            }
        }
    } else {
        None
    };
    let (tx, rx) = mpsc::channel::<RefreshMsg>();
    let cancel = CancelToken::new();
    let refresh_handle = if options.refresh {
        Some(manager.spawn_refresh_cancellable(options.mode, tx, cancel.clone()))
    } else {
        let _ = tx.send(RefreshMsg::AllDone);
        None
    };

    let done = Arc::new(AtomicBool::new(false));
    let closed = Arc::new(AtomicBool::new(false));
    let writer = spawn_refresh_writer(
        rx,
        RefreshWriter {
            initial: Some(initial),
            pipe_open,
            cached_keys: cached_all.iter().map(|entry| entry.key.clone()).collect(),
            // Only the filtered lines are actually displayed; keeping the
            // disabled ones here would force a reload on every filtered run.
            cached_lines: cached_all.iter().map(|entry| entry.line.clone()).collect(),
            manager: manager.clone(),
            session_file,
            snapshot_path,
            socket_path,
            mode: options.mode,
            show_all: options.show_all,
            all_initial,
            do_refresh: options.refresh,
            cache_generation_stale,
            generation,
            done: done.clone(),
            closed: closed.clone(),
            cancel: cancel.clone(),
            _root_lock: root_lock,
        },
    );

    // Read selections until fzf exits (user accepts, cancels or types no match).
    let selected_lines = read_selection_lines(stdout);
    // fzf has closed its stdout, so it is exiting. Disarm the forwarding target
    // before reaping it: once the child is reaped its pid may be reused, and
    // the SIGINT handler must not signal an unrelated process.
    fzf_signal.disarm();
    let status = child.wait().map_err(|e| AppError::new(e.to_string()))?;
    let interrupted = SigintGuard::interrupted();
    closed.store(true, Ordering::SeqCst);

    let code = status.code().unwrap_or(130);
    let cancelled = interrupted || code == 130 || code == 1;

    // A signal caught around the handoff must still cancel instead of falling
    // through to the action.
    if cancelled || SigintGuard::interrupted() {
        // The user cancelled: stop any package-manager commands the refresh
        // started. They must not keep downloading metadata after fzpm exits.
        cancel.cancel();
        let outcome = writer_if_done(&done, writer);
        cache::remove_session_file(&session_file_path);
        // Remove the snapshot and socket before the guard is restored, so a
        // second SIGINT cannot end the process with those files still on disk.
        cleanup.remove_files();
        // `sigint` stays alive through the cleanup so another SIGINT cannot
        // kill fzpm before the refresh and temporary-file cleanup finish. It is
        // restored when `pick` returns.
        return Ok(cancelled_outcome(outcome));
    }

    // Give the refresh a moment to persist its cache before we continue. Keep
    // the SIGINT guard installed: a Ctrl+C here cancels the refresh and runs
    // the same cleanup instead of killing fzpm with the session file and
    // snapshot still on disk. Starting an action while a metadata refresh is
    // still downloading makes both operations crawl.
    let outcome = await_writer(&done, writer, options.refresh_timeout.max(1), &cancel);
    let _ = refresh_handle;
    cache::remove_session_file(&session_file_path);
    // Remove the snapshot and socket before restoring SIGINT, so a second
    // Ctrl+C cannot terminate fzpm with those files still on disk.
    cleanup.remove_files();
    // The picker is over and the refresh has stopped. Restore the terminal's
    // normal SIGINT behavior before returning to the caller (and before any
    // package-manager action starts).
    drop(sigint);
    if SigintGuard::interrupted() {
        return Ok(cancelled_outcome(Some(outcome)));
    }

    if !status.success() {
        return Err(AppError::new(format!(
            "fzf exited with status {code}; an interactive terminal is required for the picker"
        )));
    }

    let (selected_keys, all_selected) = parse_selection(&selected_lines);
    Ok(PickOutcome {
        selected_keys,
        cancelled: false,
        all_selected,
        errors: outcome.errors,
        packages: outcome.packages,
        cache_written: outcome.wrote_cache,
    })
}

/// Build the fzf invocation. The preview command receives the cache key from
/// fzf's second tab-separated field.
fn picker_command(
    manager: &Manager,
    options: &PickerOptions,
    socket_path: Option<&Path>,
    snapshot_path: &Path,
    session_index: &str,
) -> Command {
    let exe = std::env::current_exe()
        .map(|path| path.to_string_lossy().to_string())
        .unwrap_or_else(|_| "fzpm".to_string());
    let preview_cmd = format!("{} __preview {{2}}", shell_quote(&exe));

    let mut command = Command::new(fzf_binary());
    command
        .arg("--multi")
        .arg("--delimiter=\t")
        .arg("--with-nth=1")
        .arg("--nth=1")
        .arg("--tiebreak=begin,index")
        .arg("--preview")
        .arg(&preview_cmd)
        .arg("--preview-label=alt-p: toggle preview, alt-j/k/u/d: scroll, tab: multi-select")
        .arg("--preview-label-pos=bottom")
        .arg("--preview-window=down:50%:wrap")
        .arg("--bind=alt-p:toggle-preview")
        .arg("--bind=alt-d:preview-half-page-down,alt-u:preview-half-page-up")
        .arg("--bind=alt-k:preview-up,alt-j:preview-down")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .env("FZPM_SESSION_INDEX", session_index)
        .env("FZPM_PICKER_MODE", options.mode.name())
        .env("FZPM_CACHE_DIR", cache_root());

    // The preview is a new `fzpm __preview` process, so it only sees the
    // enabled backends through the environment. Forward an explicit
    // `--backend`/`FZPM_BACKENDS` filter so the ALL card cannot advertise a
    // manager the action excluded.
    if let Some(enabled) = &manager.config.global.enabled {
        let value = enabled
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>()
            .join(",");
        command.env("FZPM_BACKENDS", value);
    }
    if let Some(socket) = socket_path {
        command
            .arg(format!("--listen={}", socket.display()))
            .arg("--id-nth=-1")
            .env("FZPM_RELOAD_FILE", snapshot_path.as_os_str());
    }
    command
}

/// Write the cached rows to fzf and report whether its input pipe stayed open
/// and whether the synthetic ALL row was part of the initial list.
fn write_initial_list(
    stdin: std::process::ChildStdin,
    cached: &[cache::IndexEntry],
    show_all: bool,
) -> (BufWriter<std::process::ChildStdin>, bool, bool) {
    let mut initial = BufWriter::new(stdin);
    let mut pipe_open = true;
    let mut all_written = false;
    if show_all && !cached.is_empty() {
        if writeln!(initial, "{}", Package::all_marker().index_line()).is_err() {
            pipe_open = false;
        } else {
            all_written = true;
        }
    }
    if pipe_open {
        for entry in cached {
            if writeln!(initial, "{}", entry.line).is_err() {
                pipe_open = false;
                break;
            }
        }
    }
    let _ = initial.flush();
    (initial, pipe_open, all_written)
}

fn read_selection_lines(stdout: std::process::ChildStdout) -> Vec<String> {
    BufReader::new(stdout)
        .lines()
        .map_while(std::result::Result::ok)
        .collect()
}

fn spawn_refresh_writer(
    rx: mpsc::Receiver<RefreshMsg>,
    context: RefreshWriter,
) -> thread::JoinHandle<WriterOutcome> {
    thread::spawn(move || write_refresh_stream(rx, context))
}

fn write_refresh_stream(
    rx: mpsc::Receiver<RefreshMsg>,
    mut context: RefreshWriter,
) -> WriterOutcome {
    let mut outcome = WriterOutcome::default();
    let mut writer = context
        .initial
        .take()
        .expect("initial writer is present while the refresh runs");
    let mut seen = std::mem::take(&mut context.cached_keys);
    let mut displayed: HashSet<String> = context.cached_lines.drain(..).collect();
    let all_line = Package::all_marker().index_line();
    // `all_initial` is based on the filtered list actually written to fzf,
    // not the unfiltered cache rows used for change detection.
    let mut all_displayed = context.all_initial;
    if all_displayed {
        displayed.insert(all_line.clone());
    }
    let mut pipe_open = context.pipe_open;
    // A picker refresh never runs privileged metadata refreshes. Any backend
    // whose freshness depends on `root_refresh` therefore keeps a stale
    // metadata statistic on every picker refresh, exactly like the synchronous
    // automatic policy. Backends whose `list` refreshes metadata itself
    // (flatpak, AUR, pacman via `checkupdates`) clear an old flag on success.
    let root_refresh_required: HashSet<String> = context
        .manager
        .root_refreshes(context.mode)
        .into_iter()
        .map(|request| request.backend.as_str().to_string())
        .collect();

    while let Ok(msg) = rx.recv() {
        match msg {
            RefreshMsg::Package(pkg) => {
                // The initial list only carries ALL when it already had cached
                // update rows. Stream the marker ahead of the first fresh row
                // otherwise, so the live/append-only list still offers it.
                if context.show_all && !all_displayed {
                    if pipe_open && writeln!(writer, "{all_line}").is_err() {
                        pipe_open = false;
                    }
                    displayed.insert(all_line.clone());
                    all_displayed = true;
                }
                // Always keep the freshest record for previews.
                let _ = cache::append_session(&mut context.session_file, &pkg);
                if seen.insert(pkg.key.clone())
                    && pipe_open
                    && writeln!(writer, "{}", pkg.index_line()).is_err()
                {
                    pipe_open = false;
                }
                displayed.insert(pkg.index_line());
                outcome.packages.insert(pkg.key.clone(), pkg);
            }
            RefreshMsg::Done {
                backend,
                count,
                error,
                duration_ms,
            } => {
                // A cancelled refresh is expected to report killed commands.
                // Do not surface those as backend failures; the caller already
                // warns that the cache refresh did not finish.
                if context.cancel.is_cancelled() {
                    continue;
                }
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
            RefreshMsg::AllDone => break,
        }
    }
    let _ = writer.flush();
    drop(writer);

    if context.do_refresh && !context.cancel.is_cancelled() {
        let mut packages: Vec<Package> = outcome.packages.values().cloned().collect();
        // Preserve the previous snapshot for backends that failed, so a
        // transient network problem does not wipe their cached data. Do not do
        // that for a stale update cache: its rows predate an action that started a command
        // and would keep showing updates that are gone.
        let failed: HashSet<String> = outcome
            .stats
            .iter()
            .filter(|stat| stat.error.is_some())
            .map(|stat| stat.backend.clone())
            .collect();
        let keep_old = !failed.is_empty()
            && !(context.cache_generation_stale && context.mode == Mode::Updates);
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
                // Another writer may have replaced the cache immediately
                // after our write. Reload the coherent snapshot so the fzf
                // reload matches what the cache now contains.
                cache::load_coherent(context.mode)
                    .map(|snapshot| snapshot.packages)
                    .unwrap_or(refreshed.packages)
            }
            Err(err) => {
                outcome.errors.push(format!("cache write: {err}"));
                outcome.packages.values().cloned().collect()
            }
        };
        // Rows from disabled or unavailable backends may be kept in the cache,
        // but they must not enter the list fzf reloads.
        let visible: Vec<Package> = packages
            .iter()
            .filter(|pkg| context.manager.allows(&pkg.backend))
            .cloned()
            .collect();

        // The streamed list can only grow, so rows that disappeared from the
        // fresh snapshot (for example packages we just updated) would stay
        // visible forever. Replace fzf's input with the authoritative snapshot
        // when that happened. Only reload data built under the current
        // generation: an action that started a command may have superseded it.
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
                    // consume the snapshot then, so do not leave it behind for
                    // the age-based pruner.
                    if context.closed.load(Ordering::SeqCst) {
                        let _ = std::fs::remove_file(&context.snapshot_path);
                    }
                }
                Err(err) => outcome.errors.push(format!("snapshot write: {err}")),
            }
        }
    }

    context.done.store(true, Ordering::SeqCst);
    outcome
}

fn writer_if_done(
    done: &AtomicBool,
    writer: thread::JoinHandle<WriterOutcome>,
) -> Option<WriterOutcome> {
    done.load(Ordering::SeqCst)
        .then(|| writer.join().unwrap_or_default())
}

fn cancelled_outcome(outcome: Option<WriterOutcome>) -> PickOutcome {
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

fn await_writer(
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

fn parse_selection(lines: &[String]) -> (Vec<String>, bool) {
    let mut selected_keys = Vec::new();
    let mut all_selected = false;
    let mut seen = HashSet::new();
    for line in lines {
        let Some((_, key)) = line.rsplit_once('\t') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() || !seen.insert(key.to_string()) {
            continue;
        }
        if key == "__all__" {
            all_selected = true;
        } else {
            selected_keys.push(key.to_string());
        }
    }
    (selected_keys, all_selected)
}

/// Print a compact selection table used before the confirmation prompt.
pub fn selection_table(packages: &[Package]) -> String {
    let color = color_enabled();
    let versions: Vec<String> = packages.iter().map(Package::version_label).collect();
    let mut backend_width = 8;
    let mut name_width = 8;
    let mut version_width = 8;
    let mut source_width = 8;
    for (pkg, version) in packages.iter().zip(versions.iter()) {
        backend_width = backend_width.max(pkg.backend.label().len());
        name_width = name_width.max(pkg.name.chars().count());
        version_width = version_width.max(version.chars().count());
        source_width = source_width.max(pkg.source_label().chars().count());
    }
    let header = format!(
        "  {}  {}  {}  {}",
        pad("BACKEND", backend_width),
        pad("PACKAGE", name_width),
        pad("VERSION", version_width),
        pad("SOURCE", source_width)
    );
    let mut out = String::new();
    out.push_str(&crate::util::paint(color, "1", header.trim_end()));
    out.push('\n');
    for (pkg, version) in packages.iter().zip(versions.iter()) {
        out.push_str(&format!(
            "  {}  {}  {}  {}\n",
            pad(pkg.backend.label(), backend_width),
            pad(&pkg.name, name_width),
            pad(version, version_width),
            pad(&pkg.source_label(), source_width)
        ));
    }
    out.trim_end().to_string()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;

    #[test]
    fn selection_lines_are_deduplicated_and_flag_the_all_marker() {
        let lines = vec![
            "foo\tpacman:::foo".to_string(),
            "foo\tpacman:::foo".to_string(),
            "ALL\t__all__".to_string(),
            "malformed".to_string(),
            "empty\t".to_string(),
        ];
        let (keys, all) = parse_selection(&lines);
        assert_eq!(keys, vec!["pacman:::foo"]);
        assert!(all);
    }

    #[test]
    fn picker_forwards_the_backend_filter_to_preview() {
        let config = crate::backend::Config {
            global: crate::backend::GlobalConfig {
                no_sudo: false,
                confirm: false,
                enabled: Some(vec![
                    crate::model::BackendId::Pacman,
                    crate::model::BackendId::Apt,
                ]),
            },
            pacman: crate::backend::PacmanConfig {
                pacman_db: PathBuf::from("/tmp"),
                pacman_cmd: "pacman".into(),
                checkupdates_cmd: "checkupdates".into(),
            },
            aur: crate::backend::AurConfig {
                aur_helper: None,
                pacman_db: PathBuf::from("/tmp"),
            },
            flatpak: crate::backend::FlatpakConfig {
                flatpak_cmd: "flatpak".into(),
            },
            apt: crate::backend::AptConfig {
                apt_get: "apt-get".into(),
                apt_list: "apt".into(),
                apt_lists: PathBuf::from("/tmp"),
                dpkg_status: PathBuf::from("/tmp/status"),
            },
            dnf: crate::backend::DnfConfig {
                dnf_cmd: "dnf".into(),
            },
        };
        let manager = Manager::detect(config);
        let options = PickerOptions {
            mode: Mode::Updates,
            show_all: true,
            refresh: false,
            refresh_timeout: 1,
        };
        let command = picker_command(
            &manager,
            &options,
            None,
            Path::new("/tmp/snapshot"),
            "/tmp/session",
        );
        let forwarded = command
            .get_envs()
            .find(|(key, _)| *key == std::ffi::OsStr::new("FZPM_BACKENDS"))
            .and_then(|(_, value)| value);
        assert_eq!(forwarded, Some(std::ffi::OsStr::new("pacman,apt")));
    }

    #[test]
    fn reload_posts_the_fzf_action() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("fzf.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 512];
            loop {
                let n = stream.read(&mut chunk).expect("read request");
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..n]);
                if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&request[..end]);
                    let body_len = head
                        .lines()
                        .find_map(|line| line.strip_prefix("Content-Length:"))
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if request.len() >= end + 4 + body_len {
                        break;
                    }
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .expect("write response");
            String::from_utf8_lossy(&request).to_string()
        });

        post_reload(&socket).expect("reload request");
        let request = server.join().unwrap();
        assert!(request.starts_with("POST / HTTP/1.1"), "{request}");
        assert!(
            request.contains("reload-sync(cat \"$FZPM_RELOAD_FILE\")"),
            "{request}"
        );
    }
}
