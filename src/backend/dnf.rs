// SPDX-License-Identifier: GPL-2.0-only

use std::collections::HashMap;

use super::{Action, Backend, BackendError, CommandSpec, DnfConfig, Plan, Preview};
use crate::cache::Mode;
use crate::model::{BackendId, Package, Status};
use crate::util::run_capture_env;

pub struct Dnf {
    cfg: DnfConfig,
}

impl Dnf {
    pub fn new(cfg: DnfConfig) -> Self {
        Self { cfg }
    }

    fn installed(&self) -> HashMap<String, String> {
        let mut map = HashMap::new();
        if let Ok(output) = super::run_text(
            &self.cfg.dnf_cmd,
            &[
                "-q",
                "repoquery",
                "--installed",
                "--qf",
                "%{name}\t%{evr}\n",
            ],
        ) {
            map = parse_installed_map(&output);
        }
        map
    }

    /// Run a query with the refresh thread's cancellation token installed.
    ///
    /// Threads spawned for concurrency start with an empty thread-local, so
    /// the token must be captured on the backend thread and reinstalled here.
    fn with_token<R>(token: Option<crate::cancel::CancelToken>, f: impl FnOnce() -> R) -> R {
        crate::cancel::with_token(token.unwrap_or_default(), f)
    }

    fn collect_available(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, String> {
        let format = "%{name}\t%{evr}\t%{summary}\t%{repoid}\t%{size}\t%{installsize}\t%{url}\t%{license}\t%{arch}\n";
        // dnf decides the candidate with --latest-limit=1. We store exactly
        // what it reports; there is no local version comparison.
        // `-C` makes an unprivileged dnf read the root/system cache instead of
        // a separate per-user cache. The system cache is what dnf-makecache or
        // our explicit `sudo dnf makecache --refresh` maintains.
        //
        // The installed-version query is independent of the available query,
        // and both are cache-only reads, so run them concurrently.
        let token = crate::cancel::current();
        let (installed, output) = std::thread::scope(|scope| {
            let installed_token = token.clone();
            let installed =
                scope.spawn(move || Self::with_token(installed_token, || self.installed()));
            let output = Self::with_token(token, || {
                super::run_text(
                    &self.cfg.dnf_cmd,
                    &[
                        "-q",
                        "-C",
                        "repoquery",
                        "--available",
                        "--latest-limit=1",
                        "--qf",
                        format,
                    ],
                )
            });
            (
                installed.join().expect("dnf installed query panicked"),
                output,
            )
        });
        let packages = parse_available_rows(&output?, &installed);
        let count = packages.len();
        for pkg in packages {
            sink(pkg);
        }
        Ok(count)
    }

    fn collect_installed(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, String> {
        let output = super::run_text(
            &self.cfg.dnf_cmd,
            &[
                "-q",
                "repoquery",
                "--installed",
                "--qf",
                "%{name}\t%{evr}\t%{summary}\t%{size}\t%{url}\t%{license}\t%{arch}\n",
            ],
        )?;
        let packages = parse_installed_rows(&output);
        let count = packages.len();
        for pkg in packages {
            sink(pkg);
        }
        Ok(count)
    }

    fn collect_updates(&self, sink: &mut dyn FnMut(Package)) -> std::result::Result<usize, String> {
        // `check-update` is dnf's authoritative upgrade answer (exit 100
        // means "updates available"). The installed-version query is
        // independent and cache-only, so run it alongside.
        let token = crate::cancel::current();
        let (installed, output) = std::thread::scope(|scope| {
            let installed_token = token.clone();
            let installed =
                scope.spawn(move || Self::with_token(installed_token, || self.installed()));
            let output = Self::with_token(token, || {
                run_capture_env(
                    &self.cfg.dnf_cmd,
                    &[
                        "-q".to_string(),
                        "-C".to_string(),
                        "check-update".to_string(),
                    ],
                    &[("LC_ALL", "C".into()), ("LANG", "C".into())],
                )
            });
            (
                installed.join().expect("dnf installed query panicked"),
                output,
            )
        });
        let output = output.map_err(|e| e.to_string())?;
        if !output.status.success() && output.status.code() != Some(100) {
            return Err(super::command_failure(
                &self.cfg.dnf_cmd,
                &["check-update"],
                &output.status,
                &output.stderr,
            ));
        }
        let packages = parse_update_rows(&String::from_utf8_lossy(&output.stdout), &installed);
        let count = packages.len();
        for pkg in packages {
            sink(pkg);
        }
        Ok(count)
    }
}

/// Parse the `name<TAB>version` output from `dnf repoquery --installed`.
pub fn parse_installed_map(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let mut fields = line.split('\t');
        let (Some(name), Some(version)) = (fields.next(), fields.next()) else {
            continue;
        };
        if !name.is_empty() {
            // Only the first two columns are meaningful here; callers may
            // reuse a richer --qf format.
            map.insert(name.to_string(), version.trim().to_string());
        }
    }
    map
}

/// Parse `dnf repoquery --available --qf ...` output.
pub fn parse_available_rows(text: &str, installed: &HashMap<String, String>) -> Vec<Package> {
    let mut packages = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 9 || f[0].is_empty() {
            continue;
        }
        let mut pkg = Package::new(BackendId::Dnf, f[3], "", f[0], f[1]);
        pkg.description = f[2].to_string();
        pkg.download_size = f[4].parse().unwrap_or(0);
        pkg.installed_size = f[5].parse().unwrap_or(0);
        pkg.url = f[6].to_string();
        pkg.license = f[7].to_string();
        pkg.arch = f[8].to_string();
        if let Some(version) = installed.get(f[0]) {
            pkg.status = Status::Installed;
            pkg.installed_version = Some(version.clone());
        }
        packages.push(pkg);
    }
    packages
}

/// Parse `dnf repoquery --installed --qf ...` output.
pub fn parse_installed_rows(text: &str) -> Vec<Package> {
    let mut packages = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 7 || f[0].is_empty() {
            continue;
        }
        let mut pkg = Package::new(BackendId::Dnf, "local", "", f[0], f[1]);
        pkg.status = Status::Installed;
        pkg.installed_version = Some(f[1].to_string());
        pkg.description = f[2].to_string();
        pkg.installed_size = f[3].parse().unwrap_or(0);
        pkg.url = f[4].to_string();
        pkg.license = f[5].to_string();
        pkg.arch = f[6].to_string();
        packages.push(pkg);
    }
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    packages
}

/// Parse `dnf check-update` output.
pub fn parse_update_rows(text: &str, installed: &HashMap<String, String>) -> Vec<Package> {
    let mut packages = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("Last metadata") {
            continue;
        }
        // Everything after this marker describes obsoleted packages, not
        // pending upgrades.
        if line.eq_ignore_ascii_case("Obsoleting Packages") {
            break;
        }
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 3 {
            continue;
        }
        let Some((name, arch)) = f[0].rsplit_once('.') else {
            // Headers (including localized ones) are not package.arch rows.
            continue;
        };
        if name.is_empty() || arch.is_empty() {
            continue;
        }
        let version = f[1];
        let repo = f[2];
        let from = installed.get(name).cloned().unwrap_or_default();
        let mut pkg = Package::new(BackendId::Dnf, repo, "", name, version);
        pkg.status = Status::Upgrade { from: from.clone() };
        pkg.installed_version = if from.is_empty() { None } else { Some(from) };
        packages.push(pkg);
    }
    packages
}

impl Dnf {
    fn collect_plans(
        &self,
        action: Action,
        packages: &[Package],
        all: bool,
        remove_deps: bool,
    ) -> std::result::Result<Vec<Plan>, String> {
        let names = super::unique_names(packages);
        let cmd = self.cfg.dnf_cmd.clone();
        let (label, sub, with_names, refresh) = match action {
            Action::Install => {
                let Some(selected) = super::require_names(&names) else {
                    return Ok(Vec::new());
                };
                (
                    super::plan_label("dnf", "install", selected.len(), "package", "packages"),
                    "install",
                    true,
                    true,
                )
            }
            Action::Update if all => (
                "dnf — upgrade all packages".to_string(),
                "upgrade",
                false,
                true,
            ),
            Action::Update => {
                let Some(selected) = super::require_names(&names) else {
                    return Ok(Vec::new());
                };
                (
                    super::plan_label("dnf", "update", selected.len(), "package", "packages"),
                    "upgrade",
                    true,
                    true,
                )
            }
            Action::Remove => {
                let Some(selected) = super::require_names(&names) else {
                    return Ok(Vec::new());
                };
                (
                    super::plan_label("dnf", "remove", selected.len(), "package", "packages"),
                    "remove",
                    true,
                    false,
                )
            }
        };
        let mut argv = vec![cmd, "-y".into()];
        if refresh {
            argv.push("--refresh".into());
        }
        // dnf already removes dependencies that are no longer needed when its
        // clean_requirements_on_remove configuration is enabled (the upstream
        // default). Respect that setting by default; the explicit opt-out must
        // override it or --no-autoremove would silently depend on dnf.conf.
        if action == Action::Remove && !remove_deps {
            argv.push("--setopt=clean_requirements_on_remove=False".into());
        }
        argv.push(sub.into());
        if with_names {
            argv.push("--".into());
            argv.extend(names);
        }
        let plan = Plan::new(BackendId::Dnf, label, argv).requiring_root();
        Ok(vec![plan])
    }
}

impl Backend for Dnf {
    fn id(&self) -> BackendId {
        BackendId::Dnf
    }

    fn is_available(&self) -> bool {
        crate::util::command_exists(&self.cfg.dnf_cmd)
    }

    fn list_available(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, BackendError> {
        self.collect_available(sink).map_err(BackendError::from)
    }

    fn list_installed(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, BackendError> {
        self.collect_installed(sink).map_err(BackendError::from)
    }

    fn list_updates(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, BackendError> {
        self.collect_updates(sink).map_err(BackendError::from)
    }

    fn preview(&self, package: &Package, _installed: bool) -> Preview {
        Preview::Command(CommandSpec {
            program: self.cfg.dnf_cmd.clone(),
            args: vec!["info".to_string(), package.name.clone()],
        })
    }

    fn plans(
        &self,
        action: Action,
        packages: &[Package],
        all: bool,
        remove_deps: bool,
    ) -> std::result::Result<Vec<Plan>, BackendError> {
        self.collect_plans(action, packages, all, remove_deps)
            .map_err(BackendError::from)
    }

    fn root_refresh(&self, mode: Mode) -> Option<super::RefreshRequest> {
        if !matches!(mode, Mode::Available | Mode::Updates) {
            return None;
        }
        Some(super::RefreshRequest::root(
            BackendId::Dnf,
            "dnf — refresh package metadata",
            vec![
                self.cfg.dnf_cmd.clone(),
                "makecache".into(),
                "--refresh".into(),
            ],
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localized_headers_and_obsoleting_rows_are_not_updates() {
        let installed = HashMap::new();
        let text = "Letzte Metadaten-Überprüfung: vor 1h\n\
                    foo.x86_64 2.0-1 updates\n\
                    Obsoleting Packages\n\
                    oldpkg.x86_64 1.0-1 updates\n\
                    oldpkg.x86_64 0.9-1 @System\n";
        let packages = parse_update_rows(text, &installed);
        assert_eq!(packages.len(), 1);
        assert_eq!(packages[0].name, "foo");
    }
}
