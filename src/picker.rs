// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::backend::{Manager, RefreshMsg};
use crate::cache::{self, Mode};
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

struct WriterOutcome {
    packages: HashMap<String, Package>,
    stats: Vec<BackendStat>,
    errors: Vec<String>,
    wrote_cache: bool,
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
}

impl Drop for PickerCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.snapshot);
        if let Some(socket) = &self.socket {
            let _ = std::fs::remove_file(socket);
        }
    }
}

pub fn pick(manager: &Manager, options: &PickerOptions) -> Result<PickOutcome> {
    let cached = cache::load_index(options.mode);
    let cached_keys: HashSet<String> = cached.iter().map(|e| e.key.clone()).collect();
    let cached_lines: Vec<String> = cached.iter().map(|e| e.line.clone()).collect();
    let cache_was_stale = cache::is_stale(options.mode);
    let generation = cache::generation();
    let snapshot_path = cache::snapshot_path();
    let socket_path = reload_socket();
    let _cleanup = PickerCleanup {
        snapshot: snapshot_path.clone(),
        socket: socket_path.clone(),
    };

    let (session_file_path, mut session_file) = cache::create_session_file()?;
    let session_file_env = session_file_path.to_string_lossy().to_string();
    cache::prune_snapshots();

    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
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
        .arg("--preview-label=alt-p: toggle description, alt-j/k: scroll, tab: multi-select")
        .arg("--preview-label-pos=bottom")
        .arg("--preview-window=down:50%:wrap")
        .arg("--bind=alt-p:toggle-preview")
        .arg("--bind=alt-d:preview-half-page-down,alt-u:preview-half-page-up")
        .arg("--bind=alt-k:preview-up,alt-j:preview-down")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .env("FZPM_SESSION_INDEX", &session_file_env)
        .env("FZPM_PICKER_MODE", options.mode.name())
        .env("FZPM_CACHE_DIR", cache_root());

    if let Some(socket) = &socket_path {
        command
            .arg(format!("--listen={}", socket.display()))
            .arg("--id-nth=-1")
            .env("FZPM_RELOAD_FILE", snapshot_path.as_os_str());
    }

    let mut child = command.spawn().map_err(|e| {
        AppError::new(format!(
            "failed to launch fzf ({}): {e}. Install fzf or pass package names directly.",
            fzf_binary()
        ))
    })?;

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
    let mut initial = BufWriter::new(stdin);
    let mut pipe_open = true;
    if options.show_all && writeln!(initial, "{}", Package::all_marker().index_line()).is_err() {
        pipe_open = false;
    }
    if pipe_open {
        for entry in &cached {
            if writeln!(initial, "{}", entry.line).is_err() {
                pipe_open = false;
                break;
            }
        }
    }
    let _ = initial.flush();

    let (tx, rx) = mpsc::channel::<RefreshMsg>();
    let refresh_handle = if options.refresh {
        Some(manager.spawn_refresh(options.mode, tx))
    } else {
        let _ = tx.send(RefreshMsg::AllDone);
        None
    };

    let done = Arc::new(AtomicBool::new(false));
    let done_flag = done.clone();
    let closed = Arc::new(AtomicBool::new(false));
    let closed_flag = closed.clone();
    let mode = options.mode;
    let do_refresh = options.refresh;
    let show_all = options.show_all;
    let writer = thread::spawn(move || {
        let mut outcome = WriterOutcome {
            packages: HashMap::new(),
            stats: Vec::new(),
            errors: Vec::new(),
            wrote_cache: false,
        };
        let mut writer = initial;
        let mut seen = cached_keys;
        let mut displayed: HashSet<String> = cached_lines.into_iter().collect();
        if show_all {
            displayed.insert(Package::all_marker().index_line());
        }
        let mut pipe_open = pipe_open;

        loop {
            let msg = match rx.recv() {
                Ok(msg) => msg,
                Err(_) => break,
            };
            match msg {
                RefreshMsg::Package(pkg) => {
                    // Always keep the freshest record for previews.
                    let _ = cache::append_session(&mut session_file, &pkg);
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
                    if let Some(err) = &error {
                        outcome.errors.push(format!("{}: {}", backend.label(), err));
                    }
                    outcome.stats.push(BackendStat {
                        backend: backend.as_str().to_string(),
                        count,
                        duration_ms,
                        error,
                        note: None,
                    });
                }
                RefreshMsg::AllDone => break,
            }
        }
        let _ = writer.flush();
        drop(writer);

        if do_refresh {
            let mut packages: Vec<Package> = outcome.packages.values().cloned().collect();
            // Preserve the previous snapshot for backends that failed, so a
            // transient network problem does not wipe their cached data. Do
            // not do that for a stale update cache: its rows predate a
            // successful action and would keep showing updates that are gone.
            let failed: HashSet<&str> = outcome
                .stats
                .iter()
                .filter(|s| s.error.is_some())
                .map(|s| s.backend.as_str())
                .collect();
            let keep_old = !failed.is_empty() && !(cache_was_stale && mode == Mode::Updates);
            if keep_old {
                for old in cache::load_packages(mode) {
                    if failed.contains(old.backend.as_str()) {
                        packages.push(old);
                    }
                }
            }
            match cache::write_cache_at(mode, &packages, &outcome.stats, &generation) {
                Ok(_) => outcome.wrote_cache = true,
                Err(err) => outcome.errors.push(format!("cache write: {err}")),
            }

            // The streamed list can only grow, so rows that disappeared from
            // the fresh snapshot (for example packages we just updated) would
            // stay visible forever. Replace fzf's input with the authoritative
            // snapshot when that happened. Only reload data built under the
            // current generation: a successful action may have superseded it.
            let lines = cache::snapshot_lines(&packages, show_all);
            let fresh: HashSet<&str> = lines.iter().map(String::as_str).collect();
            let shown: HashSet<&str> = displayed.iter().map(String::as_str).collect();
            if fresh != shown
                && !closed_flag.load(Ordering::SeqCst)
                && cache::generation() == generation
            {
                match cache::write_snapshot(&snapshot_path, &lines) {
                    Ok(()) => {
                        if let Some(socket) = &socket_path {
                            let _ = post_reload(socket);
                        }
                        // fzf may have exited while we were writing. Nothing
                        // can consume the snapshot then, so do not leave it
                        // behind for the age-based pruner.
                        if closed_flag.load(Ordering::SeqCst) {
                            let _ = std::fs::remove_file(&snapshot_path);
                        }
                    }
                    Err(err) => outcome.errors.push(format!("snapshot write: {err}")),
                }
            }
        }

        done_flag.store(true, Ordering::SeqCst);
        outcome
    });

    // Read selections until fzf exits (user accepts, cancels or types no match).
    let mut selected_lines = Vec::new();
    let reader = BufReader::new(stdout);
    for line in reader.lines() {
        match line {
            Ok(line) => selected_lines.push(line),
            Err(_) => break,
        }
    }
    let status = child.wait().map_err(|e| AppError::new(e.to_string()))?;
    closed.store(true, Ordering::SeqCst);

    let code = status.code().unwrap_or(130);
    if code == 130 || code == 1 {
        // The user cancelled: do not make them wait for slow backends.
        if done.load(Ordering::SeqCst) {
            let outcome = writer.join().unwrap_or(WriterOutcome {
                packages: HashMap::new(),
                stats: Vec::new(),
                errors: Vec::new(),
                wrote_cache: false,
            });
            cache::remove_session_file(&session_file_path);
            return Ok(PickOutcome {
                selected_keys: Vec::new(),
                cancelled: true,
                all_selected: false,
                errors: outcome.errors,
                packages: outcome.packages,
                cache_written: outcome.wrote_cache,
            });
        }
        cache::remove_session_file(&session_file_path);
        return Ok(PickOutcome {
            selected_keys: Vec::new(),
            cancelled: true,
            all_selected: false,
            errors: Vec::new(),
            packages: HashMap::new(),
            cache_written: false,
        });
    }

    // Give the refresh a moment to persist its cache before we continue.
    let started = Instant::now();
    let mut outcome = None;
    while started.elapsed() < Duration::from_secs(options.refresh_timeout.max(1)) {
        if done.load(Ordering::SeqCst) {
            outcome = Some(writer.join().unwrap_or(WriterOutcome {
                packages: HashMap::new(),
                stats: Vec::new(),
                errors: Vec::new(),
                wrote_cache: false,
            }));
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let outcome = match outcome {
        Some(outcome) => outcome,
        None => {
            // The refresh is still in flight. Resolve selections from the
            // session/shard store and let the thread finish in the background.
            WriterOutcome {
                packages: HashMap::new(),
                stats: Vec::new(),
                errors: vec!["package cache refresh is still running".to_string()],
                wrote_cache: false,
            }
        }
    };
    let _ = refresh_handle; // thread exits with the process if still running

    cache::remove_session_file(&session_file_path);

    if !status.success() {
        return Err(AppError::new(format!(
            "fzf exited with status {code}; an interactive terminal is required for the picker"
        )));
    }

    let mut selected_keys = Vec::new();
    let mut all_selected = false;
    let mut seen = HashSet::new();
    for line in selected_lines {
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

    Ok(PickOutcome {
        selected_keys,
        cancelled: false,
        all_selected,
        errors: outcome.errors,
        packages: outcome.packages,
        cache_written: outcome.wrote_cache,
    })
}

/// Print a compact selection table used before the confirmation prompt.
pub fn selection_table(packages: &[Package], action: crate::backend::Action) -> String {
    let color = color_enabled();
    let versions: Vec<String> = packages
        .iter()
        .map(|pkg| match &pkg.status {
            crate::model::Status::Upgrade { from } if !from.is_empty() => {
                format!("{from} → {}", pkg.version)
            }
            _ => {
                if pkg.version.is_empty() {
                    "?".to_string()
                } else {
                    pkg.version.clone()
                }
            }
        })
        .collect();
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
    let _ = action;
    out.trim_end().to_string()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;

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
