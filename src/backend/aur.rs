// SPDX-License-Identifier: GPL-2.0-only

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use super::pacman;
use super::{Action, AurConfig, Backend, BackendError, CommandSpec, Plan, Preview};
use crate::cache::Mode;
use crate::model::{BackendId, Package, Status};
use crate::util::run_capture_env;

pub struct Aur {
    cfg: AurConfig,
    helper: String,
    /// A compatibility fallback that listed from the helper's local name
    /// cache because its live listing failed. It is cleared by a later live
    /// listing in the same process.
    fallback: Mutex<Option<FallbackListing>>,
}

struct FallbackListing {
    mode: Mode,
    note: String,
}

impl Aur {
    pub fn new(cfg: AurConfig) -> Self {
        let helper = cfg.aur_helper.clone().unwrap_or_else(|| "paru".to_string());
        Self {
            cfg,
            helper,
            fallback: Mutex::new(None),
        }
    }

    fn fallback(&self) -> MutexGuard<'_, Option<FallbackListing>> {
        self.fallback
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn installed(&self) -> HashMap<String, String> {
        pacman::installed_versions(&self.cfg.pacman_db)
    }

    fn collect_available(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, String> {
        let installed = self.installed();
        let (output, names_only) = match super::run_text(&self.helper, &["-Sl", "aur"]) {
            Ok(output) => {
                *self.fallback() = None;
                (output, false)
            }
            Err(primary_err) => {
                // Fallback for paru's own name cache if `-Sl aur` is unsupported.
                let cache = crate::util::home_dir()
                    .map(|home| home.join(".cache/paru/packages.aur"))
                    .filter(|path| path.is_file());
                match cache {
                    Some(path) => {
                        *self.fallback() = Some(FallbackListing {
                            mode: Mode::Available,
                            note: format!(
                                "{primary_err}; using the cached paru package list instead of a live refresh"
                            ),
                        });
                        (
                            std::fs::read_to_string(path).map_err(|e| e.to_string())?,
                            true,
                        )
                    }
                    None => return Err(primary_err),
                }
            }
        };

        let packages = parse_list_output(&output, names_only, &installed);
        let count = packages.len();
        for pkg in packages {
            sink(pkg);
        }
        Ok(count)
    }

    // Installed AUR packages are also present in pacman's local database (the
    // AUR helper builds normal pacman packages), so they are listed by the
    // pacman backend. Listing them again here would make the remove picker try
    // to remove the same package twice.
    fn collect_installed(
        &self,
        _sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, String> {
        Ok(0)
    }

    fn collect_updates(&self, sink: &mut dyn FnMut(Package)) -> std::result::Result<usize, String> {
        let installed = self.installed();
        let owned: Vec<String> = vec!["-Qua".to_string()];
        let raw = run_capture_env(
            &self.helper,
            &owned,
            &[("LC_ALL", "C".into()), ("LANG", "C".into())],
        )
        .map_err(|e| e.to_string())?;
        // paru/yay exit specifically with status 1 and no stdout when there is
        // nothing to update. Warnings are benign, but an explicit `error:` line
        // must not become a fresh "no updates" statistic.
        if raw.status.code() == Some(1)
            && raw.stdout.is_empty()
            && super::stderr_is_benign(&raw.stderr)
        {
            return Ok(0);
        }
        if !raw.status.success() {
            let detail = String::from_utf8_lossy(&raw.stderr).trim().to_string();
            return Err(if detail.is_empty() {
                format!("{} -Qua failed ({})", self.helper, raw.status)
            } else {
                format!("{} -Qua failed ({}): {detail}", self.helper, raw.status)
            });
        }
        let output = String::from_utf8_lossy(&raw.stdout).into_owned();
        let packages = parse_updates_output(&output, &installed);
        let count = packages.len();
        for pkg in packages {
            sink(pkg);
        }
        Ok(count)
    }
}

/// Parse `paru/yay -Sl aur` (or the names-only fallback cache).
pub fn parse_list_output(
    output: &str,
    names_only: bool,
    installed: &HashMap<String, String>,
) -> Vec<Package> {
    let mut packages = Vec::new();
    for line in output.lines() {
        let mut parts = line.split_whitespace();
        let (name, raw_version) = if names_only {
            let Some(name) = parts.next() else {
                continue;
            };
            (name, "")
        } else {
            let (Some(repo), Some(name)) = (parts.next(), parts.next()) else {
                continue;
            };
            if repo != "aur" {
                continue;
            }
            (name, parts.next().unwrap_or(""))
        };
        let version = if raw_version == "unknown-version" || raw_version == "unknown" {
            String::new()
        } else {
            raw_version.to_string()
        };
        let mut pkg = Package::new(BackendId::Aur, "aur", "", name, version);
        if let Some(installed_version) = installed.get(name) {
            pkg.status = Status::Installed;
            if pkg.version.is_empty() {
                pkg.version = installed_version.clone();
            }
            pkg.installed_version = Some(installed_version.clone());
        }
        pkg.description = "Arch User Repository package".to_string();
        pkg.extra.push((
            "AUR URL".into(),
            format!("https://aur.archlinux.org/packages/{}", name),
        ));
        packages.push(pkg);
    }
    packages
}

/// Parse `paru/yay -Qua` output (`name old -> new`).
pub fn parse_updates_output(output: &str, installed: &HashMap<String, String>) -> Vec<Package> {
    let mut packages = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        let Some(old) = parts.next() else {
            continue;
        };
        let arrow = parts.next().unwrap_or("");
        if arrow != "->" {
            continue;
        }
        let Some(new) = parts.next() else {
            continue;
        };
        let from = installed
            .get(name)
            .cloned()
            .unwrap_or_else(|| old.to_string());
        let mut pkg = Package::new(BackendId::Aur, "aur", "", name, new);
        pkg.status = Status::Upgrade { from: from.clone() };
        pkg.installed_version = Some(from);
        pkg.description = "Arch User Repository package".to_string();
        pkg.extra.push((
            "AUR URL".into(),
            format!("https://aur.archlinux.org/packages/{}", name),
        ));
        packages.push(pkg);
    }
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    packages
}

impl Aur {
    fn collect_plans(
        &self,
        action: Action,
        packages: &[Package],
        all: bool,
        remove_deps: bool,
    ) -> std::result::Result<Vec<Plan>, String> {
        let names = super::unique_names(packages);
        let helper = self.helper.clone();
        let helper_name = self.cfg.aur_helper_name().unwrap_or_else(|| helper.clone());

        // Only force the AUR source when every selected package is a known AUR
        // entry; unresolved pass-through names must be allowed to resolve to a
        // repository package first.
        let all_known_aur = !names.is_empty() && packages.iter().all(|p| p.repo == "aur");

        let (label, argv) = match action {
            Action::Install => {
                let Some(selected) = super::require_names(&names) else {
                    return Ok(Vec::new());
                };
                let label = format!(
                    "{} from the AUR",
                    super::plan_label(
                        &helper_name,
                        "install",
                        selected.len(),
                        "package",
                        "packages"
                    )
                );
                let mut argv = vec![helper, "-S".into(), "--refresh".into(), "--sudoloop".into()];
                if all_known_aur {
                    argv.push("--aur".into());
                }
                argv.extend(["--needed".into(), "--noconfirm".into(), "--".into()]);
                argv.extend(selected.iter().cloned());
                (label, argv)
            }
            Action::Update if all => (
                format!("{} — full system upgrade (repos + AUR)", helper_name),
                vec![
                    helper,
                    "-Syu".into(),
                    "--sudoloop".into(),
                    "--noconfirm".into(),
                ],
            ),
            Action::Update => {
                let Some(selected) = super::require_names(&names) else {
                    return Ok(Vec::new());
                };
                let label = super::plan_label(
                    &helper_name,
                    "update",
                    selected.len(),
                    "AUR package",
                    "AUR packages",
                );
                let mut argv = vec![helper, "-S".into(), "--refresh".into(), "--sudoloop".into()];
                if all_known_aur {
                    argv.push("--aur".into());
                }
                argv.extend(["--noconfirm".into(), "--".into()]);
                argv.extend(selected.iter().cloned());
                (label, argv)
            }
            Action::Remove => {
                let Some(selected) = super::require_names(&names) else {
                    return Ok(Vec::new());
                };
                let label = super::plan_label(
                    &helper_name,
                    "remove",
                    selected.len(),
                    "package",
                    "packages",
                );
                let mut argv = vec![
                    helper,
                    if remove_deps { "-Rs" } else { "-R" }.into(),
                    "--sudoloop".into(),
                    "--noconfirm".into(),
                    "--".into(),
                ];
                argv.extend(selected.iter().cloned());
                (label, argv)
            }
        };

        // AUR helpers run as the user but invoke sudo for the install phase.
        let plan = Plan::new(BackendId::Aur, label, argv).requiring_auth();
        Ok(vec![plan])
    }
}

impl Backend for Aur {
    fn id(&self) -> BackendId {
        BackendId::Aur
    }

    fn is_available(&self) -> bool {
        crate::util::command_exists(&self.helper)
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

    fn preview(&self, package: &Package, installed: bool) -> Preview {
        match &self.cfg.aur_helper {
            Some(helper) => Preview::Command(CommandSpec {
                program: helper.clone(),
                args: vec![
                    if installed { "-Qi" } else { "-Siia" }.to_string(),
                    package.name.clone(),
                ],
            }),
            None => Preview::Text(format!(
                "No AUR helper is available.\nAUR URL : https://aur.archlinux.org/packages/{}\n",
                package.name
            )),
        }
    }

    fn metadata_note(&self, mode: Mode) -> Option<String> {
        self.fallback()
            .as_ref()
            .filter(|fallback| fallback.mode == mode)
            .map(|fallback| fallback.note.clone())
    }

    fn metadata_failed(&self, mode: Mode) -> bool {
        self.fallback()
            .as_ref()
            .is_some_and(|fallback| fallback.mode == mode)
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
}
