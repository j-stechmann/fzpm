// SPDX-License-Identifier: GPL-2.0-only

//! Cancellation for in-flight backend refreshes.
//!
//! The picker starts a background refresh and may need to stop it when the
//! user cancels, or when accepting an action and the refresh did not finish
//! before the timeout. Backend commands are spawned in their own process
//! group while a token is active, so cancelling the token terminates the
//! command and anything it started.
//!
//! A token is scoped to a thread with [`with_token`]. Only the backend
//! refresh threads install one; synchronous refreshes and actions are not
//! affected, so Ctrl-C on those paths keeps its normal terminal semantics.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Default)]
pub struct CancelToken {
    inner: Arc<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    cancelled: AtomicBool,
    #[cfg(unix)]
    pids: Mutex<HashSet<u32>>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Ask every registered command to stop. On Unix each command runs in its
    /// own process group, so the whole group is killed and no child can keep
    /// downloading metadata after fzpm has moved on.
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        #[cfg(unix)]
        {
            let Ok(pids) = self.inner.pids.lock() else {
                return;
            };
            for &pid in pids.iter() {
                kill_group(pid);
            }
        }
    }

    pub(crate) fn register(&self, pid: u32) -> Option<PidGuard> {
        #[cfg(unix)]
        {
            if self.is_cancelled() {
                return None;
            }
            let mut pids = self.inner.pids.lock().ok()?;
            if self.is_cancelled() {
                return None;
            }
            pids.insert(pid);
            Some(PidGuard {
                token: self.clone(),
                pid,
            })
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            if self.is_cancelled() {
                None
            } else {
                Some(PidGuard {})
            }
        }
    }

    fn unregister(&self, pid: u32) {
        #[cfg(unix)]
        if let Ok(mut pids) = self.inner.pids.lock() {
            pids.remove(&pid);
        }
        #[cfg(not(unix))]
        let _ = pid;
    }
}

pub(crate) struct PidGuard {
    #[cfg(unix)]
    token: CancelToken,
    #[cfg(unix)]
    pid: u32,
}

impl Drop for PidGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        self.token.unregister(self.pid);
    }
}

/// Kill the process group led by `pid`.
#[cfg(unix)]
pub(crate) fn kill_group(pid: u32) {
    // A negative pid signals the process group led by `pid`.
    unsafe {
        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
    }
}

#[cfg(not(unix))]
pub(crate) fn kill_group(_pid: u32) {}

thread_local! {
    static CURRENT: RefCell<Option<CancelToken>> = const { RefCell::new(None) };
}

/// Install `token` as the current thread's cancellation scope.
pub fn with_token<R>(token: CancelToken, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<CancelToken>);
    impl Drop for Reset {
        fn drop(&mut self) {
            let previous = self.0.take();
            CURRENT.with(|cell| *cell.borrow_mut() = previous);
        }
    }

    let previous = CURRENT.with(|cell| cell.replace(Some(token)));
    let _reset = Reset(previous);
    f()
}

/// The token for the current refresh thread, if any.
pub fn current() -> Option<CancelToken> {
    CURRENT.with(|cell| cell.borrow().clone())
}

/// Whether the current refresh thread has been asked to stop.
pub fn cancelled() -> bool {
    current().map(|token| token.is_cancelled()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn cancellation_is_visible_to_the_scope() {
        let token = CancelToken::new();
        assert!(!cancelled());
        with_token(token.clone(), || {
            assert!(!cancelled());
            token.cancel();
            assert!(cancelled());
        });
        assert!(!cancelled());
    }

    #[cfg(unix)]
    #[test]
    fn cancel_kills_a_child_in_its_process_group() {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};

        let token = CancelToken::new();
        let mut command = Command::new("sleep");
        command.arg("30").stdin(Stdio::null()).process_group(0);
        let mut child = command.spawn().unwrap();
        let _guard = token.register(child.id()).unwrap();
        token.cancel();
        let started = Instant::now();
        let status = child.wait().unwrap();
        assert!(!status.success());
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "cancelled child took too long to exit"
        );
    }
}
