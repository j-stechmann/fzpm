// SPDX-License-Identifier: GPL-2.0-only

//! Display, fzf index and tab-separated record formatting for `Package`.

use crate::util::{pad, sanitize_field, truncate};

use super::backend::{BackendId, Status};
use super::{LIST_SEP, Package};

impl Package {
    /// How the version is shown in lists and the confirmation summary.
    ///
    /// Updates render as `old → new`; an unknown version renders as `?`.
    pub fn version_label(&self) -> String {
        match &self.status {
            Status::Upgrade { from } if !from.is_empty() => {
                if self.version.is_empty() {
                    from.clone()
                } else {
                    format!("{from} → {}", self.version)
                }
            }
            _ => {
                if self.version.is_empty() {
                    "?".to_string()
                } else {
                    self.version.clone()
                }
            }
        }
    }

    pub fn source_label(&self) -> String {
        match self.backend {
            BackendId::Pacman => {
                if self.repo.is_empty() {
                    "pacman".to_string()
                } else {
                    self.repo.clone()
                }
            }
            BackendId::Aur => "AUR".to_string(),
            BackendId::Flatpak => {
                let base = if self.repo.is_empty() {
                    "flatpak".to_string()
                } else {
                    format!("flatpak/{}", self.repo)
                };
                if self.scope.is_empty() {
                    base
                } else {
                    let branch = self.branch().unwrap_or("");
                    if branch.is_empty() {
                        format!("{base} ({})", self.scope)
                    } else {
                        format!("{base} ({}, {branch})", self.scope)
                    }
                }
            }
            BackendId::Apt => {
                if self.repo.is_empty() {
                    "apt".to_string()
                } else {
                    format!("apt/{}", self.repo)
                }
            }
            BackendId::Dnf => {
                if self.repo.is_empty() {
                    "dnf".to_string()
                } else {
                    format!("dnf/{}", self.repo)
                }
            }
        }
    }

    /// Human readable list line (used by the selection list and `fzpm list`).
    pub fn display(&self) -> String {
        if self.is_all_marker() {
            return format!(
                "{}  {}",
                pad("ALL", 30),
                "update every available update (pacman, AUR, flatpak, …)"
            );
        }
        let marker = if self.is_installed() { "*" } else { " " };
        let name = pad(&truncate(&self.name, 30), 30);
        let source = format!("[{}]", self.source_label());
        // Keep the installation/branch suffix visible; it is what
        // distinguishes two installed Flatpak refs.
        let source = pad(&truncate(&source, 40), 40);
        let desc = truncate(&self.description, 88);
        let version = pad(&truncate(&self.version_label(), 28), 28);
        format!("{marker} {name}  {version}  {source}  {desc}")
    }

    /// Compact one-line summary used by the ALL preview and confirmation list.
    ///
    /// Every field is sanitized so a package manager's metadata cannot inject
    /// tabs, line breaks or terminal control sequences into either view.
    pub fn summary_line(&self) -> String {
        format!(
            "  {}  {}  [{}]",
            sanitize_field(&self.name),
            sanitize_field(&self.version_label()),
            sanitize_field(&self.source_label())
        )
    }

    /// The line piped into fzf: `<name>\t<key>`. Only the name is shown;
    /// the full metadata is rendered by the preview card.
    pub fn index_line(&self) -> String {
        format!(
            "{}\t{}",
            sanitize_field(&self.name),
            sanitize_field(&self.key)
        )
    }

    /// Full record, stored in the per-shard cache and the session index.
    ///
    /// Field order (tab-separated): key, name, version, backend, repo, scope,
    /// status, installed version, description, URL, download size, installed
    /// size, dependencies, provides, license, architecture, packager, build
    /// date, extra metadata.
    pub fn record_line(&self) -> String {
        let sep = LIST_SEP.to_string();
        let deps = self
            .deps
            .iter()
            .map(|d| sanitize_field(d))
            .collect::<Vec<_>>()
            .join(&sep);
        let provides = self
            .provides
            .iter()
            .map(|p| sanitize_field(p))
            .collect::<Vec<_>>()
            .join(&sep);
        let extra = self
            .extra
            .iter()
            .map(|(k, v)| format!("{}={}", sanitize_field(k), sanitize_field(v)))
            .collect::<Vec<_>>()
            .join(&sep);
        [
            sanitize_field(&self.key),
            sanitize_field(&self.name),
            sanitize_field(&self.version),
            sanitize_field(self.backend.as_str()),
            sanitize_field(&self.repo),
            sanitize_field(&self.scope),
            sanitize_field(&self.status.code()),
            sanitize_field(self.installed_version.as_deref().unwrap_or("")),
            sanitize_field(&self.description),
            sanitize_field(&self.url),
            self.download_size.to_string(),
            self.installed_size.to_string(),
            deps,
            provides,
            sanitize_field(&self.license),
            sanitize_field(&self.arch),
            sanitize_field(&self.packager),
            self.build_date.to_string(),
            extra,
        ]
        .join("\t")
    }

    pub fn from_record(line: &str) -> Option<Self> {
        let fields: Vec<&str> = line.split('\t').collect();
        // Cache files are normally written by fzpm itself, but a crashed or
        // edited cache is still untrusted input. Sanitize every string field
        // so parsing then re-serializing a record is stable and can never
        // smuggle control characters back into the tab-separated format.
        let [
            key,
            name,
            version,
            backend,
            repo,
            scope,
            status,
            installed_version,
            description,
            url,
            download_size,
            installed_size,
            deps,
            provides,
            license,
            arch,
            packager,
            build_date,
            extra,
            ..,
        ] = fields.as_slice()
        else {
            return None;
        };
        let field = |value: &str| sanitize_field(value);
        let backend = BackendId::parse(&field(backend))?;
        let status = Status::parse(&field(status))?;
        let deps = if deps.is_empty() {
            Vec::new()
        } else {
            deps.split(LIST_SEP).map(sanitize_field).collect()
        };
        let provides = if provides.is_empty() {
            Vec::new()
        } else {
            provides.split(LIST_SEP).map(sanitize_field).collect()
        };
        let extra = if extra.is_empty() {
            Vec::new()
        } else {
            extra
                .split(LIST_SEP)
                .filter_map(|entry| entry.split_once('='))
                .map(|(key, value)| (sanitize_field(key), sanitize_field(value)))
                .collect()
        };
        Some(Self {
            key: field(key),
            name: field(name),
            version: field(version),
            backend,
            repo: field(repo),
            scope: field(scope),
            status,
            installed_version: {
                let value = field(installed_version);
                if value.is_empty() { None } else { Some(value) }
            },
            description: field(description),
            url: field(url),
            download_size: download_size.parse().unwrap_or(0),
            installed_size: installed_size.parse().unwrap_or(0),
            deps,
            provides,
            license: field(license),
            arch: field(arch),
            packager: field(packager),
            build_date: build_date.parse().unwrap_or(0),
            extra,
        })
    }
}
