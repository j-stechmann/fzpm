// SPDX-License-Identifier: GPL-2.0-only

use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};

use crate::backend::Manager;
use crate::cache;
use crate::error::{AppError, Result};
use crate::model::Package;
use crate::util::{cache_root, shell_quote};

use super::PickerOptions;
use super::signals::FzfSignalTarget;

pub(super) fn fzf_binary() -> String {
    std::env::var("FZPM_FZF_CMD").unwrap_or_else(|_| "fzf".to_string())
}

/// Build the fzf invocation. The preview command receives the cache key from
/// fzf's second tab-separated field.
pub(super) fn picker_command(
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
pub(super) fn write_initial_list(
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

pub(super) fn read_selection_lines(stdout: std::process::ChildStdout) -> Vec<String> {
    BufReader::new(stdout)
        .lines()
        .map_while(std::result::Result::ok)
        .collect()
}

/// Owns the fzf child and its SIGINT forwarding target.
pub(super) struct FzfProcess {
    child: Child,
    signal: FzfSignalTarget,
    /// Whether the child has already been waited on. Drop must not try to kill
    /// a reaped pid because it may have been reused by another process.
    reaped: bool,
}

impl FzfProcess {
    pub(super) fn spawn(mut command: Command) -> Result<Self> {
        let child = command.spawn().map_err(|e| {
            AppError::new(format!(
                "failed to launch fzf ({}): {e}. Install fzf or pass package names directly.",
                fzf_binary()
            ))
        })?;
        let signal = FzfSignalTarget::register(child.id());
        Ok(Self {
            child,
            signal,
            reaped: false,
        })
    }

    pub(super) fn take_stdin(&mut self) -> Result<ChildStdin> {
        self.child
            .stdin
            .take()
            .ok_or_else(|| AppError::new("fzf stdin unavailable"))
    }

    pub(super) fn take_stdout(&mut self) -> Result<ChildStdout> {
        self.child
            .stdout
            .take()
            .ok_or_else(|| AppError::new("fzf stdout unavailable"))
    }

    pub(super) fn disarm(&self) {
        self.signal.disarm();
    }

    pub(super) fn kill_and_wait(&mut self) {
        // Disarm before reaping: once the child is reaped its pid may be
        // reused, and the SIGINT handler must not signal that process.
        self.disarm();
        if self.reaped {
            return;
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.reaped = true;
    }

    pub(super) fn wait(&mut self) -> std::io::Result<ExitStatus> {
        let status = self.child.wait();
        if status.is_ok() {
            self.reaped = true;
        }
        status
    }
}

impl Drop for FzfProcess {
    fn drop(&mut self) {
        // Any early return after spawning fzf (for example a later lock or
        // setup failure) must not leave the child running on the terminal.
        self.kill_and_wait();
    }
}
