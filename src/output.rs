// SPDX-License-Identifier: GPL-2.0-only

use serde::Serialize;

use crate::error::Result;

/// User-facing output. In `--json` mode, human output is redirected to stderr
/// so that stdout stays machine-parseable.
#[derive(Clone, Copy, Debug)]
pub struct Out {
    pub json: bool,
    pub quiet: bool,
}

/// Emit a user-facing warning to stderr.
///
/// `Out::warn` and low-level modules that cannot carry an `Out` share this one
/// path so warning formatting stays consistent.
pub(crate) fn warn_stderr(message: impl AsRef<str>) {
    eprintln!("warning: {}", message.as_ref());
}

impl Out {
    pub fn new(json: bool, quiet: bool) -> Self {
        Self { json, quiet }
    }

    pub fn info(&self, message: impl AsRef<str>) {
        if self.quiet {
            return;
        }
        if self.json {
            eprintln!("{}", message.as_ref());
        } else {
            crate::outln!("{}", message.as_ref());
        }
    }

    /// Human-facing content that must survive `--quiet` because it is the
    /// operation's actual result or confirmation evidence.
    pub fn essential(&self, message: impl AsRef<str>) {
        if self.json {
            eprintln!("{}", message.as_ref());
        } else {
            crate::outln!("{}", message.as_ref());
        }
    }

    pub fn warn(&self, message: impl AsRef<str>) {
        warn_stderr(message);
    }

    pub fn error(&self, message: impl AsRef<str>) {
        eprintln!("error: {}", message.as_ref());
    }

    /// A human-facing note that belongs on stderr, such as a trailing count.
    ///
    /// Keeping it off stdout means `fzpm list | head` still yields clean rows,
    /// and `--quiet` suppresses it.
    pub fn note(&self, message: impl AsRef<str>) {
        if self.quiet {
            return;
        }
        eprintln!("{}", message.as_ref());
    }

    /// Write an interactive prompt to the stream that keeps stdout clean in
    /// `--json` mode. The caller flushes afterwards.
    pub fn prompt(&self, message: &str) {
        if self.json {
            eprint!("{message}");
        } else {
            print!("{message}");
        }
    }

    pub fn print_json<T: Serialize>(&self, value: &T) -> Result<()> {
        if !self.json {
            return Ok(());
        }
        let json = serde_json::to_string(value)
            .map_err(|e| crate::error::AppError::new(format!("cannot serialize JSON: {e}")))?;
        crate::outln!("{json}");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Serialize;

    #[derive(Serialize)]
    struct Sample {
        ok: bool,
    }

    #[test]
    fn output_modes_do_not_panic() {
        let human = Out::new(false, false);
        human.info("human info");
        human.warn("human warning");
        human.error("human error");
        human.note("human note");
        human.prompt("prompt? ");
        assert!(human.print_json(&Sample { ok: true }).is_ok());

        let quiet = Out::new(false, true);
        quiet.info("suppressed");
        quiet.note("suppressed note");
        quiet.warn("still visible warning");
        assert!(quiet.print_json(&Sample { ok: true }).is_ok());

        let json = Out::new(true, false);
        json.info("redirected to stderr");
        assert!(json.print_json(&Sample { ok: true }).is_ok());

        let machine_quiet = Out::new(true, true);
        machine_quiet.info("suppressed");
        assert!(machine_quiet.print_json(&Sample { ok: false }).is_ok());
    }
}
