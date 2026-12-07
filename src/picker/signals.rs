// SPDX-License-Identifier: GPL-2.0-only

use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(unix)]
use std::sync::atomic::AtomicI32;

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
pub(super) struct SigintGuard {
    previous: libc::sigaction,
}

#[cfg(unix)]
impl SigintGuard {
    pub(super) fn install() -> Option<Self> {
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

    pub(super) fn interrupted() -> bool {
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
pub(super) struct SigintGuard;

#[cfg(not(unix))]
impl SigintGuard {
    pub(super) fn install() -> Option<Self> {
        None
    }

    pub(super) fn interrupted() -> bool {
        false
    }
}

/// Makes the picker SIGINT handler able to forward a direct signal to fzf.
#[cfg(unix)]
pub(super) struct FzfSignalTarget;

#[cfg(unix)]
impl FzfSignalTarget {
    pub(super) fn register(pid: u32) -> Self {
        PICKER_FZF_PID.store(pid as i32, Ordering::SeqCst);
        Self
    }

    pub(super) fn disarm(&self) {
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
pub(super) struct FzfSignalTarget;

#[cfg(not(unix))]
impl FzfSignalTarget {
    pub(super) fn register(_pid: u32) -> Self {
        Self
    }

    pub(super) fn disarm(&self) {}
}
