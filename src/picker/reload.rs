// SPDX-License-Identifier: GPL-2.0-only

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::cache;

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
pub(super) fn post_reload(socket: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::{Read, Write};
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

/// Owns the optional fzf `--listen` socket used for reload-sync.
pub(super) struct ReloadController {
    socket: Option<PathBuf>,
}

impl ReloadController {
    pub(super) fn new() -> Self {
        Self {
            socket: reload_socket(),
        }
    }

    pub(super) fn socket_path(&self) -> Option<&Path> {
        self.socket.as_deref()
    }
}
