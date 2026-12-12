// SPDX-License-Identifier: GPL-2.0-only

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use flate2::read::GzDecoder;
use tar::Archive;

use crate::model::{BackendId, Package};
use crate::util::truncate;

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

pub fn read_db(path: &Path) -> std::result::Result<Vec<DescEntry>, String> {
    let file = File::open(path).map_err(|e| format!("cannot open {}: {}", path.display(), e))?;
    read_db_reader(file, &path.display().to_string())
}

/// Parse a pacman sync database from memory. Used by the fuzz targets.
pub fn parse_db_bytes(bytes: &[u8]) -> std::result::Result<Vec<DescEntry>, String> {
    read_db_reader(Cursor::new(bytes), "<memory>")
}

fn read_db_reader<'a, R: Read + Seek + 'a>(
    mut file: R,
    label: &str,
) -> std::result::Result<Vec<DescEntry>, String> {
    let mut magic = [0u8; 8];
    let read = file.read(&mut magic).unwrap_or(0);
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("cannot seek {}: {}", label, e))?;

    let reader: Box<dyn Read + 'a> = if read >= 2 && magic[..2] == [0x1f, 0x8b] {
        Box::new(GzDecoder::new(file))
    } else if read >= 4 && magic[..4] == [0x28, 0xb5, 0x2f, 0xfd] {
        Box::new(
            zstd::stream::read::Decoder::new(file)
                .map_err(|e| format!("cannot open zstd {}: {}", label, e))?,
        )
    } else {
        // Plain tar: verify the ustar magic at offset 257 before treating it
        // as an uncompressed archive.
        let mut header = [0u8; 262];
        let n = file.read(&mut header).unwrap_or(0);
        file.seek(SeekFrom::Start(0))
            .map_err(|e| format!("cannot seek {}: {}", label, e))?;
        if n >= 262 && &header[257..262] == b"ustar" {
            Box::new(file)
        } else {
            return Err(format!(
                "unsupported or corrupt package database {} (unknown compression)",
                label
            ));
        }
    };

    let mut archive = Archive::new(reader);
    let mut entries = Vec::new();
    let iter = archive
        .entries()
        .map_err(|e| format!("cannot read archive {}: {}", label, e))?;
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

/// One row from `pacman -Qu` / `checkupdates` (`name from -> to`).
pub(super) fn entry_to_package_plain(repo: &str, entry: &DescEntry) -> Option<Package> {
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
