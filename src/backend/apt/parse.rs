// SPDX-License-Identifier: GPL-2.0-only

//! Debian control-file, `apt list` and dpkg status parsing.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::Path;

use flate2::read::GzDecoder;

use crate::model::{BackendId, Package, Status};
use crate::util::parallel_map;

pub(super) fn component_from_filename(name: &str) -> String {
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

pub(super) fn stanza_to_package(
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

pub(super) fn split_list(value: Option<&String>) -> Vec<String> {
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
pub(super) fn read_lists_parallel(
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

pub(super) fn read_stanzas(
    path: &Path,
) -> std::result::Result<Vec<HashMap<String, String>>, String> {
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
