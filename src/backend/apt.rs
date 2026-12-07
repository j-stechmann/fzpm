// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use flate2::read::GzDecoder;
use std::io::Read;

use super::{Action, AptConfig, Backend, BackendError, CommandSpec, Plan, Preview};
use crate::cache::Mode;
use crate::model::{BackendId, Package, Status};
use crate::util::{parallel_map, run_capture_env};

pub struct Apt {
    cfg: AptConfig,
}

impl Apt {
    pub fn new(cfg: AptConfig) -> Self {
        Self { cfg }
    }

    fn lists(&self) -> Vec<(String, std::path::PathBuf)> {
        let Ok(entries) = std::fs::read_dir(&self.cfg.apt_lists) else {
            return Vec::new();
        };
        let mut files = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.contains("_Packages") {
                continue;
            }
            if name.ends_with(".lz4") || name.ends_with(".zst") || name.ends_with(".xz") {
                continue;
            }
            let component = component_from_filename(&name);
            files.push((component, entry.path()));
        }
        files.sort_by(|a, b| a.1.cmp(&b.1));
        files
    }

    fn installed_map(&self) -> HashMap<String, String> {
        let Ok(stanzas) = read_stanzas(&self.cfg.dpkg_status) else {
            return HashMap::new();
        };
        stanzas
            .into_iter()
            .filter(|stanza| {
                stanza
                    .get("Status")
                    .map(|s| s.ends_with(" installed"))
                    .unwrap_or(false)
            })
            .filter_map(|stanza| {
                Some((
                    stanza.get("Package")?.clone(),
                    stanza.get("Version")?.clone(),
                ))
            })
            .collect()
    }

    /// The candidate version for every package, as selected by apt itself.
    /// `apt list` prints one row per package using apt's pin/candidate policy.
    fn candidates(&self) -> std::result::Result<HashMap<String, (String, String)>, String> {
        let output = run_capture_env(
            &self.cfg.apt_list,
            &["list".into(), "-o".into(), "APT::Color=0".into()],
            &[("LC_ALL", "C".into()), ("LANG", "C".into())],
        )
        .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(super::command_failure(
                &self.cfg.apt_list,
                &["list"],
                &output.status,
                &output.stderr,
            ));
        }
        Ok(parse_candidates(&String::from_utf8_lossy(&output.stdout)))
    }

    fn collect_available(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, String> {
        let files = self.lists();
        let token = crate::cancel::current();

        // The candidate list, the installed versions and the package-list
        // scan are independent, so run all three at once. `read_lists_parallel`
        // keeps the sorted file order when it merges the parsed stanzas.
        let (candidates, installed, parsed) = std::thread::scope(|scope| {
            let candidate_token = token.clone();
            let candidates = scope.spawn(move || {
                crate::cancel::with_token(candidate_token.unwrap_or_default(), || self.candidates())
            });
            let installed = scope.spawn(|| self.installed_map());
            let parsed = read_lists_parallel(&files, token.clone());
            (
                candidates.join().expect("apt candidate reader panicked"),
                installed.join().expect("dpkg status reader panicked"),
                parsed,
            )
        });
        let candidates = candidates?;

        // Full metadata for every (name, version) seen in the apt lists.
        let mut stanzas: HashMap<(String, String), (String, HashMap<String, String>)> =
            HashMap::new();
        let mut other_versions: HashMap<String, Vec<String>> = HashMap::new();
        let mut errors = Vec::new();
        for ((component, path), entries) in files.iter().zip(parsed) {
            let entries = match entries {
                Ok(entries) => entries,
                Err(err) => {
                    errors.push(format!("{}: {}", path.display(), err));
                    continue;
                }
            };
            for stanza in entries {
                let Some(name) = stanza.get("Package") else {
                    continue;
                };
                let Some(version) = stanza.get("Version") else {
                    continue;
                };
                stanzas
                    .entry((name.clone(), version.clone()))
                    .or_insert((component.clone(), stanza.clone()));
                other_versions
                    .entry(name.clone())
                    .or_default()
                    .push(format!("{} {}", component, version));
            }
        }

        let mut count = 0;
        for (name, (version, suite)) in candidates {
            let (component, stanza) = stanzas
                .get(&(name.clone(), version.clone()))
                .cloned()
                .unwrap_or_default();
            let mut pkg = if stanza.is_empty() {
                Package::new(BackendId::Apt, &suite, "", &name, &version)
            } else {
                stanza_to_package(&name, &version, &suite, &component, &stanza)
            };
            if let Some(installed_version) = installed.get(&name) {
                pkg.status = Status::Installed;
                pkg.installed_version = Some(installed_version.clone());
            }
            if let Some(versions) = other_versions.get(&name) {
                let mut alternates: Vec<String> = versions
                    .iter()
                    .filter(|entry| *entry != &format!("{} {}", component, version))
                    .cloned()
                    .collect();
                alternates.sort();
                alternates.dedup();
                if !alternates.is_empty() {
                    pkg.extra.push((
                        "Also available in".into(),
                        format!("{} (not the apt candidate)", alternates.join(", ")),
                    ));
                }
            }
            count += 1;
            sink(pkg);
        }
        if count == 0 && !errors.is_empty() {
            return Err(errors.join("; "));
        }
        Ok(count)
    }

    fn collect_installed(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, String> {
        let stanzas = read_stanzas(&self.cfg.dpkg_status)?;
        let mut packages = Vec::new();
        for stanza in stanzas {
            if !stanza
                .get("Status")
                .map(|s| s.ends_with(" installed"))
                .unwrap_or(false)
            {
                continue;
            }
            let Some(name) = stanza.get("Package") else {
                continue;
            };
            let Some(version) = stanza.get("Version") else {
                continue;
            };
            let mut pkg = Package::new(BackendId::Apt, "local", "", name, version);
            pkg.status = Status::Installed;
            pkg.installed_version = Some(version.clone());
            pkg.description = stanza
                .get("Description")
                .cloned()
                .unwrap_or_default()
                .replace('\n', " ");
            pkg.url = stanza.get("Homepage").cloned().unwrap_or_default();
            pkg.installed_size = stanza
                .get("Installed-Size")
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(|kib| kib * 1024)
                .unwrap_or(0);
            pkg.deps = split_list(stanza.get("Depends"));
            pkg.provides = split_list(stanza.get("Provides"));
            pkg.arch = stanza.get("Architecture").cloned().unwrap_or_default();
            pkg.packager = stanza.get("Maintainer").cloned().unwrap_or_default();
            packages.push(pkg);
        }
        packages.sort_by(|a, b| a.name.cmp(&b.name));
        let count = packages.len();
        for pkg in packages {
            sink(pkg);
        }
        Ok(count)
    }

    fn collect_updates(&self, sink: &mut dyn FnMut(Package)) -> std::result::Result<usize, String> {
        let output = run_capture_env(
            &self.cfg.apt_list,
            &[
                "list".into(),
                "--upgradable".into(),
                "-o".into(),
                "APT::Color=0".into(),
            ],
            &[("LC_ALL", "C".into()), ("LANG", "C".into())],
        )
        .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(super::command_failure(
                &self.cfg.apt_list,
                &["list", "--upgradable"],
                &output.status,
                &output.stderr,
            ));
        }
        let packages = parse_updates(&String::from_utf8_lossy(&output.stdout));
        let count = packages.len();
        for pkg in packages {
            sink(pkg);
        }
        Ok(count)
    }

    fn apt_args(&self, args: &[&str], names: &[String]) -> Vec<String> {
        let mut argv = vec![self.cfg.apt_get.clone()];
        argv.extend(args.iter().map(|s| s.to_string()));
        if !names.is_empty() {
            argv.push("--".into());
            argv.extend(names.iter().cloned());
        }
        argv
    }
}

impl Apt {
    fn collect_plans(
        &self,
        action: Action,
        packages: &[Package],
        all: bool,
        remove_deps: bool,
    ) -> std::result::Result<Vec<Plan>, String> {
        let names = super::unique_names(packages);
        let (label, args, refresh_first): (String, Vec<&str>, bool) = match action {
            Action::Install => {
                let Some(selected) = super::require_names(&names) else {
                    return Ok(Vec::new());
                };
                (
                    super::plan_label("apt", "install", selected.len(), "package", "packages"),
                    vec!["install", "-y"],
                    true,
                )
            }
            Action::Update if all => (
                "apt — upgrade all packages".to_string(),
                vec!["upgrade", "-y"],
                true,
            ),
            Action::Update => {
                let Some(selected) = super::require_names(&names) else {
                    return Ok(Vec::new());
                };
                (
                    super::plan_label("apt", "update", selected.len(), "package", "packages"),
                    vec!["install", "-y", "--only-upgrade"],
                    true,
                )
            }
            Action::Remove => {
                let Some(selected) = super::require_names(&names) else {
                    return Ok(Vec::new());
                };
                (
                    super::plan_label("apt", "remove", selected.len(), "package", "packages"),
                    if remove_deps {
                        vec!["remove", "--auto-remove", "-y"]
                    } else {
                        vec!["remove", "--no-auto-remove", "-y"]
                    },
                    false,
                )
            }
        };

        let mut plans = Vec::new();
        if refresh_first {
            // apt-get does not refresh the package lists by itself. Since the
            // action already needs root, fetch fresh indexes before resolving
            // the install/upgrade.
            plans.push(
                Plan::new(
                    BackendId::Apt,
                    "apt — refresh package metadata",
                    self.apt_args(&["update"], &[]),
                )
                .with_env("DEBIAN_FRONTEND", "noninteractive")
                .with_env("APT_LISTCHANGES_FRONTEND", "none")
                .requiring_root(),
            );
        }
        // `upgrade` already means every upgradable package. Passing the rows
        // that happened to be cached would miss updates discovered by the
        // `apt-get update` above.
        let plan_names: &[String] = if action == Action::Update && all {
            &[]
        } else {
            &names
        };
        plans.push(
            Plan::new(BackendId::Apt, label, self.apt_args(&args, plan_names))
                .with_env("DEBIAN_FRONTEND", "noninteractive")
                .with_env("APT_LISTCHANGES_FRONTEND", "none")
                .requiring_root(),
        );
        Ok(plans)
    }
}

impl Backend for Apt {
    fn id(&self) -> BackendId {
        BackendId::Apt
    }

    fn is_available(&self) -> bool {
        self.cfg.dpkg_status.exists() && crate::util::command_exists(&self.cfg.apt_get)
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
            program: self.cfg.apt_list.clone(),
            args: vec!["show".to_string(), package.name.clone()],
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
            BackendId::Apt,
            "apt — refresh package metadata",
            vec![self.cfg.apt_get.clone(), "update".into()],
        ))
    }
}

fn component_from_filename(name: &str) -> String {
    for component in [
        "main",
        "contrib",
        "non-free-firmware",
        "non-free",
        "universe",
        "multiverse",
        "restricted",
        "backports",
    ] {
        if name.contains(&format!("_{}_", component)) {
            return component.to_string();
        }
    }
    "apt".to_string()
}

fn stanza_to_package(
    name: &str,
    version: &str,
    repo: &str,
    component: &str,
    stanza: &HashMap<String, String>,
) -> Package {
    let mut pkg = Package::new(BackendId::Apt, repo, "", name, version);
    pkg.description = stanza
        .get("Description")
        .cloned()
        .unwrap_or_default()
        .replace('\n', " ");
    pkg.url = stanza.get("Homepage").cloned().unwrap_or_default();
    pkg.download_size = stanza
        .get("Size")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0);
    pkg.installed_size = stanza
        .get("Installed-Size")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|kib| kib * 1024)
        .unwrap_or(0);
    pkg.deps = split_list(stanza.get("Depends"));
    pkg.provides = split_list(stanza.get("Provides"));
    pkg.license = stanza.get("License").cloned().unwrap_or_default();
    pkg.arch = stanza.get("Architecture").cloned().unwrap_or_default();
    pkg.packager = stanza.get("Maintainer").cloned().unwrap_or_default();
    if !component.is_empty() {
        pkg.extra.push(("Component".into(), component.to_string()));
    }
    if let Some(section) = stanza.get("Section") {
        pkg.extra.push(("Section".into(), section.clone()));
    }
    if let Some(priority) = stanza.get("Priority") {
        pkg.extra.push(("Priority".into(), priority.clone()));
    }
    pkg
}

fn split_list(value: Option<&String>) -> Vec<String> {
    value
        .map(|v| {
            v.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Parse the apt package lists concurrently. File order is preserved so the
/// "first stanza wins" merge and the error list stay deterministic.
fn read_lists_parallel(
    files: &[(String, std::path::PathBuf)],
    token: Option<crate::cancel::CancelToken>,
) -> Vec<std::result::Result<Vec<HashMap<String, String>>, String>> {
    parallel_map(files, |(_, path)| {
        let token = token.clone();
        crate::cancel::with_token(token.unwrap_or_default(), || {
            if crate::cancel::cancelled() {
                return Ok(Vec::new());
            }
            read_stanzas(path)
        })
    })
}

fn read_stanzas(path: &Path) -> std::result::Result<Vec<HashMap<String, String>>, String> {
    let file =
        std::fs::File::open(path).map_err(|e| format!("cannot open {}: {}", path.display(), e))?;
    let text = if path.extension().and_then(|e| e.to_str()) == Some("gz") {
        let mut decoder = GzDecoder::new(file);
        let mut text = String::new();
        decoder
            .read_to_string(&mut text)
            .map_err(|e| format!("cannot decompress {}: {}", path.display(), e))?;
        text
    } else {
        std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {}", path.display(), e))?
    };
    Ok(parse_stanzas(&text))
}

/// Parse Debian control-file stanzas (the format used by apt's `Packages`
/// lists and dpkg's status file). Continuation lines are folded into the
/// previous field.
pub fn parse_stanzas(text: &str) -> Vec<HashMap<String, String>> {
    let mut stanzas = Vec::new();
    let mut current: HashMap<String, String> = HashMap::new();
    let mut last_key: Option<String> = None;
    for line in text.lines() {
        if line.trim().is_empty() {
            if !current.is_empty() {
                stanzas.push(std::mem::take(&mut current));
            }
            last_key = None;
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(key) = &last_key {
                let value = current.entry(key.clone()).or_default();
                if !value.is_empty() {
                    value.push('\n');
                }
                value.push_str(line.trim());
            }
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim().to_string();
            if key.is_empty() {
                last_key = None;
                continue;
            }
            current.insert(key.clone(), value.trim().to_string());
            last_key = Some(key);
        }
    }
    if !current.is_empty() {
        stanzas.push(current);
    }
    stanzas
}

/// Parse `apt list` candidate rows. Later duplicates are ignored: apt has
/// already applied its pin/candidate policy and should print one row.
pub fn parse_candidates(text: &str) -> HashMap<String, (String, String)> {
    let mut candidates: HashMap<String, (String, String)> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("Listing") || line.starts_with("WARNING") {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(first) = parts.next() else { continue };
        let Some(version) = parts.next() else {
            continue;
        };
        if version == "-" {
            continue;
        }
        let Some((name, suite)) = first.split_once('/') else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let suite = suite.split(',').next().unwrap_or("").to_string();
        candidates
            .entry(name.to_string())
            .or_insert((version.to_string(), suite));
    }
    candidates
}

/// Parse `apt list --upgradable` rows.
pub fn parse_updates(text: &str) -> Vec<Package> {
    let mut packages: BTreeMap<String, Package> = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("Listing") {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(first) = parts.next() else { continue };
        let Some(new_version) = parts.next() else {
            continue;
        };
        let Some((name, repo)) = first.split_once('/') else {
            continue;
        };
        let from = line
            .split_once('[')
            .and_then(|(_, rest)| rest.split_once(':'))
            .map(|(_, value)| value.trim().trim_end_matches(']').trim().to_string())
            .unwrap_or_default();
        let mut pkg = Package::new(BackendId::Apt, repo, "", name, new_version);
        pkg.status = Status::Upgrade { from: from.clone() };
        pkg.installed_version = if from.is_empty() { None } else { Some(from) };
        pkg.description = "Upgradable apt package".to_string();
        packages.insert(name.to_string(), pkg);
    }
    packages.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_rows_keep_epoch_versions() {
        let packages = parse_updates("foo/stable 1:2.1 amd64 [upgradable from: 1:2.0-1]\n");
        assert_eq!(packages.len(), 1);
        assert_eq!(packages[0].version, "1:2.1");
        assert_eq!(packages[0].installed_version.as_deref(), Some("1:2.0-1"));
    }

    #[test]
    fn localized_update_rows_are_understood() {
        let packages = parse_updates(
            "Auflistung... Fertig\nfoo/stable 1:2.1 amd64 [aktualisierbar von: 1:2.0-1]\n",
        );
        assert_eq!(packages.len(), 1);
        assert_eq!(packages[0].name, "foo");
        assert_eq!(packages[0].installed_version.as_deref(), Some("1:2.0-1"));
    }
}
