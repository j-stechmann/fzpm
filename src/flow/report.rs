// SPDX-License-Identifier: GPL-2.0-only

//! JSON value objects for the `--json` action results.

use serde::Serialize;

use crate::backend::Action;
use crate::model::Package;

#[derive(Debug, Serialize)]
pub(super) struct JsonPackage {
    name: String,
    version: String,
    backend: String,
    repo: String,
    scope: String,
    status: String,
    installed_version: Option<String>,
    key: String,
}

impl From<&Package> for JsonPackage {
    fn from(pkg: &Package) -> Self {
        Self {
            name: pkg.name.clone(),
            version: pkg.version.clone(),
            backend: pkg.backend.as_str().to_string(),
            repo: pkg.repo.clone(),
            scope: pkg.scope.clone(),
            status: pkg.status.json_label(),
            installed_version: pkg.installed_version.clone(),
            key: pkg.key.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct JsonCommand {
    backend: String,
    label: String,
    command: String,
    pub(super) success: bool,
    /// A dry-run command that was planned but not executed.
    pub(super) planned: bool,
    pub(super) exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stdout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stderr: Option<String>,
}

impl JsonCommand {
    pub(super) fn new(
        backend: &str,
        label: &str,
        command: String,
        success: bool,
        exit_code: Option<i32>,
    ) -> Self {
        Self {
            backend: backend.to_string(),
            label: label.to_string(),
            command,
            success,
            planned: false,
            exit_code,
            stdout: None,
            stderr: None,
        }
    }

    pub(super) fn planned(mut self) -> Self {
        self.planned = true;
        self.success = false;
        self
    }

    pub(super) fn with_output(mut self, stdout: String, stderr: String) -> Self {
        self.stdout = Some(stdout);
        self.stderr = Some(stderr);
        self
    }
}

#[derive(Debug, Serialize)]
pub(super) struct JsonResult {
    pub(super) command: String,
    pub(super) accepted: bool,
    pub(super) success: bool,
    pub(super) dry_run: bool,
    pub(super) all: bool,
    pub(super) packages: Vec<JsonPackage>,
    pub(super) commands: Vec<JsonCommand>,
    pub(super) message: Option<String>,
    pub(super) exit_code: i32,
}

impl JsonResult {
    /// Baseline result for an action that has not executed yet.
    pub(super) fn for_action(action: Action, packages: &[Package], all: bool) -> Self {
        Self {
            command: action.verb().to_string(),
            accepted: false,
            success: false,
            dry_run: false,
            all,
            packages: packages.iter().map(JsonPackage::from).collect(),
            commands: Vec::new(),
            message: None,
            exit_code: 0,
        }
    }
}

/// Cap captured command output so a chatty package manager cannot inflate the
/// JSON result without bound.
pub(super) fn cap(value: &str) -> String {
    const LIMIT: usize = 32 * 1024;
    if value.len() <= LIMIT {
        return value.to_string();
    }
    let mut end = LIMIT;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n… ({} bytes truncated)",
        &value[..end],
        value.len() - end
    )
}
