// SPDX-License-Identifier: GPL-2.0-only

use std::path::PathBuf;

/// Tracks the picker's temporary files and removes them on every exit path.
pub(super) struct PickerSession {
    snapshot: PathBuf,
    socket: Option<PathBuf>,
    session: Option<PathBuf>,
}

impl PickerSession {
    pub(super) fn new(snapshot: PathBuf, socket: Option<PathBuf>) -> Self {
        Self {
            snapshot,
            socket,
            session: None,
        }
    }

    pub(super) fn set_session(&mut self, session: PathBuf) {
        self.session = Some(session);
    }

    /// Remove the temporary files now. Idempotent, so `Drop` can call it after
    /// an explicit call on the paths that must finish cleanup while the SIGINT
    /// guard is still installed.
    pub(super) fn remove_files(&mut self) {
        let _ = std::fs::remove_file(&self.snapshot);
        if let Some(socket) = &self.socket {
            let _ = std::fs::remove_file(socket);
        }
        if let Some(session) = &self.session {
            let _ = std::fs::remove_file(session);
        }
    }
}

impl Drop for PickerSession {
    fn drop(&mut self) {
        self.remove_files();
    }
}
