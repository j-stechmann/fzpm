// SPDX-License-Identifier: GPL-2.0-only

//! Shared sudo policy for metadata refreshes and package actions.
//!
//! Both paths must authenticate at most once, never prompt in a
//! non-interactive session, and respect `FZPM_NO_SUDO`. Keeping the policy in
//! one place makes those guarantees easy to audit.

use std::io::IsTerminal;
use std::process::{Command, Stdio};

use crate::backend::Config;
use crate::error::{AppError, Result};
use crate::output::Out;
use crate::util::is_root;

/// Whether commands on this system should be escalated with sudo.
pub fn required(config: &Config) -> bool {
    !is_root() && !config.no_sudo
}

/// Ensure sudo credentials are available.
///
/// `context` completes the sentence "Administrator privileges are required to
/// …" and should be a verb phrase such as "refresh package metadata".
pub fn ensure_authenticated(out: &Out, config: &Config, context: &str) -> Result<()> {
    if !required(config) {
        return Ok(());
    }
    // Already authenticated (or NOPASSWD)?
    if sudo_is_cached() {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        return Err(AppError::new(format!(
            "Administrator privileges are required to {context}, but stdin is not a terminal; \
             run as root or configure passwordless sudo"
        )));
    }
    out.info(format!(
        "Administrator privileges are required to {context}; authenticating with sudo…"
    ));
    let status = Command::new("sudo")
        .arg("-v")
        .status()
        .map_err(|e| AppError::new(format!("failed to run sudo: {e}")))?;
    if !status.success() {
        return Err(AppError::new("sudo authentication failed"));
    }
    Ok(())
}

fn sudo_is_cached() -> bool {
    matches!(
        Command::new("sudo")
            .args(["-n", "true"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
        Ok(status) if status.success()
    )
}
