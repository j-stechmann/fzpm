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

    pub fn warn(&self, message: impl AsRef<str>) {
        eprintln!("warning: {}", message.as_ref());
    }

    pub fn error(&self, message: impl AsRef<str>) {
        eprintln!("error: {}", message.as_ref());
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
