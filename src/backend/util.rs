// SPDX-License-Identifier: GPL-2.0-only

use crate::model::Package;
use crate::util::{count_label, run_capture_env};

pub(crate) fn run_text(program: &str, args: &[&str]) -> std::result::Result<String, String> {
    run_text_env(program, args, &[])
}

pub(crate) fn run_text_env(
    program: &str,
    args: &[&str],
    envs: &[(&str, String)],
) -> std::result::Result<String, String> {
    let owned: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let output = run_capture_env(program, &owned, envs).map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(command_failure(
            program,
            args,
            &output.status,
            &output.stderr,
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Whether status-1 stderr contains only benign warnings.
///
/// pacman can exit 1 with a configuration warning when there are no updates.
/// Anything that is not clearly a `warning:` line (`error:`, `failed:`,
/// `fatal:`, arbitrary text) is a real failure.
pub(crate) fn stderr_is_benign(stderr: &[u8]) -> bool {
    String::from_utf8_lossy(stderr)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .all(|line| {
            let line = line.trim_start();
            let line = line.strip_prefix(":: ").unwrap_or(line);
            let line = line.to_ascii_lowercase();
            line.starts_with("warning:") || line.starts_with("warning ")
        })
}

/// A failure message that always names the command and its status, even when
/// the manager wrote nothing to stderr.
pub(crate) fn command_failure(
    program: &str,
    args: &[&str],
    status: &std::process::ExitStatus,
    stderr: &[u8],
) -> String {
    let detail = String::from_utf8_lossy(stderr).trim().to_string();
    if detail.is_empty() {
        format!("{program} {} failed ({status})", args.join(" "))
    } else {
        format!("{program} {} failed: {detail}", args.join(" "))
    }
}

/// Sorted, de-duplicated package names for a backend plan.
pub(crate) fn unique_names(packages: &[Package]) -> Vec<String> {
    let mut names: Vec<String> = packages.iter().map(|pkg| pkg.name.clone()).collect();
    names.sort();
    names.dedup();
    names
}

/// The names a name-taking action will operate on, or `None` when there are
/// none and the backend should return an empty plan.
pub(crate) fn require_names(names: &[String]) -> Option<&[String]> {
    (!names.is_empty()).then_some(names)
}

/// A shared `"{prefix} — {verb} {count} {noun}"` plan label.
pub(crate) fn plan_label(
    prefix: &str,
    verb: &str,
    count: usize,
    singular: &str,
    plural: &str,
) -> String {
    format!("{prefix} — {verb} {}", count_label(count, singular, plural))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_labels_and_required_names_are_shared() {
        assert_eq!(
            plan_label("apt", "install", 1, "package", "packages"),
            "apt — install 1 package"
        );
        assert_eq!(
            plan_label("flatpak", "remove", 2, "app", "apps"),
            "flatpak — remove 2 apps"
        );
        assert!(require_names(&[]).is_none());
        let names = vec!["b".to_string(), "a".to_string()];
        assert_eq!(require_names(&names), Some(names.as_slice()));
    }
}
