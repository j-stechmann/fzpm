// SPDX-License-Identifier: GPL-2.0-only

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;
use tar::Archive;

use super::{Action, Backend, Config, Plan};
use crate::cache::Mode;
use crate::model::{BackendId, Package, Status};
use crate::util::{format_timestamp, run_capture, truncate};

/// All active sync databases. This is only used to look up metadata for the
/// names the package manager reports; no repository precedence is applied.
pub fn sync_dbs(cfg: &Config) -> Vec<(String, PathBuf)> {
    let dir = cfg.pacman_db.join("sync");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut dbs: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(".db") {
                return None;
            }
            let repo = name.trim_end_matches(".db").to_string();
            if repo.is_empty() {
                None
            } else {
                Some((repo, entry.path()))
            }
        })
        .collect();
    dbs.sort_by(|a, b| a.0.cmp(&b.0));
    dbs
}

pub struct Pacman {
    cfg: Config,
}

impl Pacman {
    pub fn new(cfg: Config) -> Self {
        Self { cfg }
    }

    fn installed_packages(&self) -> std::result::Result<Vec<Package>, String> {
        read_installed(&self.cfg.pacman_db)
    }

    fn list_available(&self, sink: &mut dyn FnMut(Package)) -> std::result::Result<usize, String> {
        // `pacman -Slq` gives pacman's package names (repeated per repository).
        // The package identity is the name; cache one row per name. Repository
        // resolution is left to pacman and is shown on demand with -Sp.
        let output =
            run_capture(&self.cfg.pacman_cmd, &["-Slq".to_string()]).map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(format!(
                "{} -Slq failed: {}",
                self.cfg.pacman_cmd,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let mut names: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty())
            .collect();
        names.sort();
        names.dedup();

        // Descriptive metadata for the list/cache. The authoritative resolved
        // package is queried lazily with `pacman -Sp` for the info card.
        let mut entries: HashMap<String, DescEntry> = HashMap::new();
        let mut errors = Vec::new();
        for (repo, path) in sync_dbs(&self.cfg) {
            match read_db(&path) {
                Ok(db_entries) => {
                    for entry in db_entries {
                        if let Some(name) = entry.get_one("NAME") {
                            entries.entry(name).or_insert(entry);
                        }
                    }
                }
                Err(err) => errors.push(format!("{}: {}", repo, err)),
            }
        }

        let installed = self.installed_packages().unwrap_or_default();
        let installed_map: HashMap<String, String> =
            installed.into_iter().map(|p| (p.name, p.version)).collect();

        let mut count = 0;
        for name in names {
            let mut pkg = entries
                .remove(&name)
                .and_then(|entry| entry_to_package_plain("", &entry))
                .unwrap_or_else(|| Package::new(BackendId::Pacman, "", "", &name, ""));
            pkg.repo.clear();
            pkg.key = format!("pacman:::{}", name);
            pkg.version.clear();
            if let Some(installed_version) = installed_map.get(&name) {
                pkg.status = Status::Installed;
                pkg.version = installed_version.clone();
                pkg.installed_version = Some(installed_version.clone());
            }
            count += 1;
            sink(pkg);
        }
        if count == 0 && !errors.is_empty() {
            return Err(errors.join("; "));
        }
        Ok(count)
    }

    fn list_installed(&self, sink: &mut dyn FnMut(Package)) -> std::result::Result<usize, String> {
        let packages = self.installed_packages()?;
        let count = packages.len();
        for pkg in packages {
            sink(pkg);
        }
        Ok(count)
    }

    fn list_updates(&self, sink: &mut dyn FnMut(Package)) -> std::result::Result<usize, String> {
        // `pacman -Qu` is pacman's authoritative update answer. We do not
        // compare repository versions ourselves.
        let output =
            run_capture(&self.cfg.pacman_cmd, &["-Qu".to_string()]).map_err(|e| e.to_string())?;
        // pacman exits 1 when there are no updates.
        if !output.status.success() && output.status.code() != Some(1) {
            return Err(format!(
                "{} -Qu failed: {}",
                self.cfg.pacman_cmd,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }

        let installed = self.installed_packages().unwrap_or_default();
        let mut packages = Vec::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 4 || fields[2] != "->" {
                continue;
            }
            let name = fields[0];
            let from = fields[1];
            let to = fields[3];
            let mut pkg = Package::new(BackendId::Pacman, "", "", name, to);
            pkg.key = format!("pacman:::{}", name);
            pkg.status = Status::Upgrade {
                from: from.to_string(),
            };
            pkg.installed_version = Some(from.to_string());

            if let Some(entry) = installed.iter().find(|p| p.name == name) {
                pkg.description = entry.description.clone();
                pkg.url = entry.url.clone();
                pkg.deps = entry.deps.clone();
                pkg.provides = entry.provides.clone();
            }
            packages.push(pkg);
        }
        packages.sort_by(|a, b| a.name.cmp(&b.name));
        let count = packages.len();
        for pkg in packages {
            sink(pkg);
        }
        Ok(count)
    }
}

impl Backend for Pacman {
    fn id(&self) -> BackendId {
        BackendId::Pacman
    }

    fn is_available(&self) -> bool {
        self.cfg.pacman_db.join("local").is_dir()
            && crate::util::command_exists(&self.cfg.pacman_cmd)
    }

    fn list(
        &self,
        mode: Mode,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, String> {
        match mode {
            Mode::Available => self.list_available(sink),
            Mode::Installed => self.list_installed(sink),
            Mode::Updates => self.list_updates(sink),
        }
    }

    fn plans(
        &self,
        action: Action,
        packages: &[Package],
        all: bool,
    ) -> std::result::Result<Vec<Plan>, String> {
        let mut names: Vec<String> = packages.iter().map(|p| p.name.clone()).collect();
        names.sort();
        names.dedup();
        let cmd = self.cfg.pacman_cmd.clone();

        let (label, argv) = match action {
            Action::Install => {
                if names.is_empty() {
                    return Ok(Vec::new());
                }
                let label = format!(
                    "pacman — install {} package{}",
                    names.len(),
                    if names.len() == 1 { "" } else { "s" }
                );
                let mut argv = vec![cmd, "-S".into(), "--needed".into(), "--noconfirm".into()];
                argv.push("--".into());
                argv.extend(names);
                (label, argv)
            }
            Action::Update if all => (
                "pacman — full system upgrade".to_string(),
                vec![cmd, "-Syu".into(), "--noconfirm".into()],
            ),
            Action::Update => {
                if names.is_empty() {
                    return Ok(Vec::new());
                }
                let label = format!(
                    "pacman — update {} package{}",
                    names.len(),
                    if names.len() == 1 { "" } else { "s" }
                );
                let mut argv = vec![cmd, "-S".into(), "--needed".into(), "--noconfirm".into()];
                argv.push("--".into());
                argv.extend(names);
                (label, argv)
            }
            Action::Remove => {
                if names.is_empty() {
                    return Ok(Vec::new());
                }
                let label = format!(
                    "pacman — remove {} package{}",
                    names.len(),
                    if names.len() == 1 { "" } else { "s" }
                );
                let mut argv = vec![cmd, "-R".into(), "--noconfirm".into()];
                argv.push("--".into());
                argv.extend(names);
                (label, argv)
            }
        };

        let mut plan = Plan::new(BackendId::Pacman, label, argv);
        plan.sudo = true;
        plan.needs_auth = true;
        Ok(vec![plan])
    }
}

#[derive(Debug, Clone, Default)]
pub struct DescEntry {
    fields: BTreeMap<String, Vec<String>>,
}

impl DescEntry {
    pub fn get_one(&self, key: &str) -> Option<String> {
        self.fields
            .get(key)
            .and_then(|values| values.first())
            .cloned()
    }

    pub fn get_all(&self, key: &str) -> Vec<String> {
        self.fields.get(key).cloned().unwrap_or_default()
    }

    pub fn get_u64(&self, key: &str) -> u64 {
        self.get_one(key)
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0)
    }

    pub fn get_i64(&self, key: &str) -> i64 {
        self.get_one(key)
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0)
    }
}

pub fn parse_desc(text: &str) -> DescEntry {
    let mut entry = DescEntry::default();
    let mut current: Option<String> = None;
    for line in text.lines() {
        if line.starts_with('%') && line.ends_with('%') && line.len() > 2 {
            let key = line[1..line.len() - 1].to_string();
            entry.fields.entry(key.clone()).or_default();
            current = Some(key);
        } else if line.trim().is_empty() {
            current = None;
        } else if let Some(key) = &current {
            entry
                .fields
                .entry(key.clone())
                .or_default()
                .push(line.trim_end().to_string());
        }
    }
    entry
}

fn read_db(path: &Path) -> std::result::Result<Vec<DescEntry>, String> {
    let mut file =
        File::open(path).map_err(|e| format!("cannot open {}: {}", path.display(), e))?;
    let mut magic = [0u8; 8];
    let read = file.read(&mut magic).unwrap_or(0);
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("cannot seek {}: {}", path.display(), e))?;

    let reader: Box<dyn Read> = if read >= 2 && magic[..2] == [0x1f, 0x8b] {
        Box::new(GzDecoder::new(file))
    } else if read >= 4 && magic[..4] == [0x28, 0xb5, 0x2f, 0xfd] {
        Box::new(
            zstd::stream::read::Decoder::new(file)
                .map_err(|e| format!("cannot open zstd {}: {}", path.display(), e))?,
        )
    } else {
        // Plain tar: verify the ustar magic at offset 257 before treating it
        // as an uncompressed archive.
        let mut header = [0u8; 262];
        let n = file.read(&mut header).unwrap_or(0);
        file.seek(SeekFrom::Start(0))
            .map_err(|e| format!("cannot seek {}: {}", path.display(), e))?;
        if n >= 262 && &header[257..262] == b"ustar" {
            Box::new(file)
        } else {
            return Err(format!(
                "unsupported or corrupt package database {} (unknown compression)",
                path.display()
            ));
        }
    };

    let mut archive = Archive::new(reader);
    let mut entries = Vec::new();
    let iter = archive
        .entries()
        .map_err(|e| format!("cannot read archive {}: {}", path.display(), e))?;
    for entry in iter {
        let mut entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let inner = match entry.path() {
            Ok(path) => path.to_path_buf(),
            Err(_) => continue,
        };
        if inner.file_name().and_then(|name| name.to_str()) != Some("desc") {
            continue;
        }
        let mut text = String::new();
        if entry.read_to_string(&mut text).is_ok() {
            let parsed = parse_desc(&text);
            if parsed.get_one("NAME").is_some() {
                entries.push(parsed);
            }
        }
    }
    Ok(entries)
}

fn entry_to_package_plain(repo: &str, entry: &DescEntry) -> Option<Package> {
    let name = entry.get_one("NAME")?;
    let version = entry.get_one("VERSION")?;
    let mut pkg = Package::new(BackendId::Pacman, repo, "", name, version);
    pkg.description = entry.get_one("DESC").unwrap_or_default();
    pkg.url = entry.get_one("URL").unwrap_or_default();
    pkg.download_size = entry.get_u64("CSIZE");
    pkg.installed_size = entry.get_u64("ISIZE");
    pkg.deps = entry.get_all("DEPENDS");
    pkg.provides = entry.get_all("PROVIDES");
    pkg.license = entry.get_all("LICENSE").join(" ");
    pkg.arch = entry.get_one("ARCH").unwrap_or_default();
    pkg.packager = entry.get_one("PACKAGER").unwrap_or_default();
    pkg.build_date = entry.get_i64("BUILDDATE");
    if let Some(base) = entry.get_one("BASE")
        && base != pkg.name
    {
        pkg.extra.push(("Base package".into(), base));
    }
    if let Some(filename) = entry.get_one("FILENAME") {
        pkg.extra.push(("Filename".into(), filename));
    }
    let replaces = entry.get_all("REPLACES");
    if !replaces.is_empty() {
        pkg.extra.push(("Replaces".into(), replaces.join(" ")));
    }
    let conflicts = entry.get_all("CONFLICTS");
    if !conflicts.is_empty() {
        pkg.extra.push(("Conflicts".into(), conflicts.join(" ")));
    }
    let optdeps = entry.get_all("OPTDEPENDS");
    if !optdeps.is_empty() {
        pkg.extra
            .push(("Optional deps".into(), truncate(&optdeps.join(", "), 400)));
    }
    Some(pkg)
}

/// Read every installed package from pacman's local database.
pub fn read_installed(db: &Path) -> std::result::Result<Vec<Package>, String> {
    let local = db.join("local");
    let entries = match std::fs::read_dir(&local) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(format!("cannot read {}: {}", local.display(), err)),
    };
    let mut packages = Vec::new();
    for entry in entries.flatten() {
        let desc = entry.path().join("desc");
        if !desc.is_file() {
            continue;
        }
        let text = match std::fs::read_to_string(&desc) {
            Ok(text) => text,
            Err(_) => continue,
        };
        let parsed = parse_desc(&text);
        let Some(name) = parsed.get_one("NAME") else {
            continue;
        };
        let Some(version) = parsed.get_one("VERSION") else {
            continue;
        };
        let mut pkg = Package::new(BackendId::Pacman, "local", "", name, version);
        pkg.status = Status::Installed;
        pkg.description = parsed.get_one("DESC").unwrap_or_default();
        pkg.url = parsed.get_one("URL").unwrap_or_default();
        pkg.installed_size = parsed.get_u64("SIZE");
        pkg.deps = parsed.get_all("DEPENDS");
        pkg.provides = parsed.get_all("PROVIDES");
        pkg.license = parsed.get_all("LICENSE").join(" ");
        pkg.arch = parsed.get_one("ARCH").unwrap_or_default();
        pkg.packager = parsed.get_one("PACKAGER").unwrap_or_default();
        pkg.build_date = parsed.get_i64("BUILDDATE");
        if let Some(reason) = parsed.get_one("REASON") {
            let label = if reason == "1" {
                "dependency"
            } else {
                "explicit"
            };
            pkg.extra.push(("Install reason".into(), label.to_string()));
        }
        let install_date = parsed.get_i64("INSTALLDATE");
        if install_date > 0 {
            pkg.extra
                .push(("Install date".into(), format_timestamp(install_date)));
        }
        packages.push(pkg);
    }
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(packages)
}

/// Installed package names, used by the AUR backend to flag installed entries.
pub fn installed_versions(db: &Path) -> HashMap<String, String> {
    read_installed(db)
        .unwrap_or_default()
        .into_iter()
        .map(|p| (p.name, p.version))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desc() {
        let text = "%NAME%\nfoo\n\n%VERSION%\n1.0-1\n\n%DESC%\nA test package\n\n%DEPENDS%\nglibc\nlibfoo\n\n%CSIZE%\n123\n";
        let entry = parse_desc(text);
        assert_eq!(entry.get_one("NAME").as_deref(), Some("foo"));
        assert_eq!(entry.get_one("VERSION").as_deref(), Some("1.0-1"));
        assert_eq!(entry.get_all("DEPENDS"), vec!["glibc", "libfoo"]);
        assert_eq!(entry.get_u64("CSIZE"), 123);
    }
}
