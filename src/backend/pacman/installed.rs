// SPDX-License-Identifier: GPL-2.0-only

use std::collections::HashMap;
use std::path::Path;

use crate::model::{BackendId, Package, Status};
use crate::util::format_timestamp;

use super::db::parse_desc;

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
        let mut pkg = Package::new(BackendId::Pacman, "local", "", name, &version);
        pkg.status = Status::Installed;
        pkg.installed_version = Some(version);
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
