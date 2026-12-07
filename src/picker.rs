// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use crate::backend::{Manager, RefreshMsg};
use crate::cache::{self, Mode};
use crate::cancel::CancelToken;
use crate::error::{AppError, Result};
use crate::model::Package;
use crate::util::{color_enabled, pad};

mod fzf;
mod reload;
mod session;
mod signals;
mod writer;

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
    let reload = reload::ReloadController::new();
    let socket_path = reload.socket_path().map(|path| path.to_path_buf());

    // A SIGINT delivered to fzpm (process group, direct signal, or a wrapper)
    // must not kill it before the picker and its temporary files are cleaned
    // up. Install the guard before `cleanup` is declared so that, when both are
    // dropped implicitly, `cleanup` runs first and the handler is restored
    // last.
    let sigint = signals::SigintGuard::install();

    let mut session = session::PickerSession::new(snapshot_path.clone(), socket_path.clone());

    let (session_file_path, session_file) = cache::create_session_file()?;
    session.set_session(session_file_path.clone());
    let session_index = session_file_path.to_string_lossy().to_string();
    cache::prune_snapshots();

    let command = fzf::picker_command(
        manager,
        options,
        socket_path.as_deref(),
        &snapshot_path,
        &session_index,
    );
    let mut fzf = fzf::FzfProcess::spawn(command)?;

    if signals::SigintGuard::interrupted() {
        // Ctrl+C arrived between installing the handler and starting fzf. Stop
        // the just-started picker and take the normal cancellation cleanup.
        // Disarm the forwarding target before reaping fzf: once it is reaped
        // its pid may be reused, and the handler must not signal that process.
        fzf.kill_and_wait();
        cache::remove_session_file(&session_file_path);
        return Ok(writer::cancelled_outcome(None));
    }

    let stdin = fzf.take_stdin()?;
    let stdout = fzf.take_stdout()?;

    // Send the pre-built snapshot before starting the backend refreshes. fzf
    // can ingest the full cached list without competing with package-manager
    // parsing/network work, which keeps the initial view complete and snappy.
    let (initial, pipe_open, all_initial) =
        fzf::write_initial_list(stdin, &cached_all, options.show_all);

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
    let writer = writer::spawn_refresh_writer(
        rx,
        writer::RefreshWriter {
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
    let selected_lines = fzf::read_selection_lines(stdout);
    // fzf has closed its stdout, so it is exiting. Disarm the forwarding target
    // before reaping it: once the child is reaped its pid may be reused, and
    // the SIGINT handler must not signal an unrelated process.
    fzf.disarm();
    let status = fzf.wait().map_err(|e| AppError::new(e.to_string()))?;
    let interrupted = signals::SigintGuard::interrupted();
    closed.store(true, Ordering::SeqCst);

    let code = status.code().unwrap_or(130);
    let cancelled = interrupted || code == 130 || code == 1;

    // A signal caught around the handoff must still cancel instead of falling
    // through to the action.
    if cancelled || signals::SigintGuard::interrupted() {
        // The user cancelled: stop any package-manager commands the refresh
        // started. They must not keep downloading metadata after fzpm exits.
        cancel.cancel();
        let outcome = writer::writer_if_done(&done, writer);
        cache::remove_session_file(&session_file_path);
        // Remove the snapshot and socket before the guard is restored, so a
        // second SIGINT cannot end the process with those files still on disk.
        session.remove_files();
        // `sigint` stays alive through the cleanup so another SIGINT cannot
        // kill fzpm before the refresh and temporary-file cleanup finish. It is
        // restored when `pick` returns.
        return Ok(writer::cancelled_outcome(outcome));
    }

    // Give the refresh a moment to persist its cache before we continue. Keep
    // the SIGINT guard installed: a Ctrl+C here cancels the refresh and runs
    // the same cleanup instead of killing fzpm with the session file and
    // snapshot still on disk. Starting an action while a metadata refresh is
    // still downloading makes both operations crawl.
    let outcome = writer::await_writer(&done, writer, options.refresh_timeout.max(1), &cancel);
    let _ = refresh_handle;
    cache::remove_session_file(&session_file_path);
    // Remove the snapshot and socket before restoring SIGINT, so a second
    // Ctrl+C cannot terminate fzpm with those files still on disk.
    session.remove_files();
    // The picker is over and the refresh has stopped. Restore the terminal's
    // normal SIGINT behavior before returning to the caller (and before any
    // package-manager action starts).
    drop(sigint);
    if signals::SigintGuard::interrupted() {
        return Ok(writer::cancelled_outcome(Some(outcome)));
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
    use std::path::{Path, PathBuf};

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
        let command = fzf::picker_command(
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

        reload::post_reload(&socket).expect("reload request");
        let request = server.join().unwrap();
        assert!(request.starts_with("POST / HTTP/1.1"), "{request}");
        assert!(
            request.contains("reload-sync(cat \"$FZPM_RELOAD_FILE\")"),
            "{request}"
        );
    }
}
