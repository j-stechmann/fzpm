// SPDX-License-Identifier: GPL-2.0-only

use std::fmt;
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};

use crate::util::{pad, sanitize_field, truncate};

pub const LIST_SEP: char = '\u{1f}';

/// Extra-metadata keys that more than one module reads back.
pub const EXTRA_APP_ID: &str = "App ID";
pub const EXTRA_BRANCH: &str = "Branch";
pub const EXTRA_INSTALLATION: &str = "Installation";

/// Result of refreshing one backend; stored in the cache metadata.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackendStat {
    pub backend: String,
    /// Rows currently cached for this backend, including preserved rows from
    /// a previous snapshot when `preserved` is true.
    pub count: usize,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub error: Option<String>,
    /// How fresh this backend's data is, e.g. "fresh via checkupdates" or
    /// "metadata not refreshed (needs sudo or failed)".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The rows were carried over from a previous snapshot because the
    /// backend was not part of this refresh. Preserved statistics never count
    /// as fresh coverage.
    #[serde(default)]
    pub preserved: bool,
    /// The backend was listed, but its metadata refresh was skipped or failed
    /// (privileged or rootless). Its rows may miss updates, so an empty update
    /// view is not trusted as current.
    #[serde(default)]
    pub metadata_stale: bool,
}

impl BackendStat {
    /// Whether this statistic proves that the backend was listed in the
    /// current snapshot. Preserved and failed statistics do not.
    ///
    /// Privileged metadata freshness is tracked separately by
    /// `metadata_stale`: a rootless rebuild may still display cached rows, but
    /// must not turn an empty update result into a current answer.
    pub fn is_fresh(&self) -> bool {
        !self.preserved && self.error.is_none()
    }

    /// Whether this statistic's metadata is known not to be current.
    ///
    /// Older snapshots in the current cache format can carry the evidence only
    /// in a note, so keep recognising that wording when preserving one.
    pub fn metadata_is_stale(&self) -> bool {
        self.metadata_stale
            || self
                .note
                .as_deref()
                .is_some_and(|note| note.contains("metadata not refreshed"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BackendId {
    Pacman,
    Aur,
    Flatpak,
    Apt,
    Dnf,
    Custom(String),
}

impl BackendId {
    pub fn as_str(&self) -> &str {
        match self {
            BackendId::Pacman => "pacman",
            BackendId::Aur => "aur",
            BackendId::Flatpak => "flatpak",
            BackendId::Apt => "apt",
            BackendId::Dnf => "dnf",
            BackendId::Custom(name) => name,
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "pacman" | "arch" => Some(BackendId::Pacman),
            "aur" | "paru" | "yay" => Some(BackendId::Aur),
            "flatpak" => Some(BackendId::Flatpak),
            "apt" | "apt-get" | "debian" => Some(BackendId::Apt),
            "dnf" | "rpm" | "fedora" => Some(BackendId::Dnf),
            other if !other.is_empty() => Some(BackendId::Custom(other.to_string())),
            _ => None,
        }
    }

    /// Parse only the canonical backend names used as package-name prefixes.
    ///
    /// Aliases such as `rpm` or `debian` stay available for `--backend` and
    /// `FZPM_BACKENDS`, but a package name like `rpm:amd64` is an apt
    /// architecture qualifier, not a request to pin the dnf backend.
    pub fn parse_canonical(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "pacman" => Some(BackendId::Pacman),
            "aur" => Some(BackendId::Aur),
            "flatpak" => Some(BackendId::Flatpak),
            "apt" => Some(BackendId::Apt),
            "dnf" => Some(BackendId::Dnf),
            _ => None,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            BackendId::Pacman => "pacman",
            BackendId::Aur => "AUR",
            BackendId::Flatpak => "flatpak",
            BackendId::Apt => "apt",
            BackendId::Dnf => "dnf",
            BackendId::Custom(name) => name,
        }
    }

    /// Whether this is one of the built-in backends (not a custom name).
    pub fn is_builtin(&self) -> bool {
        !matches!(self, BackendId::Custom(_))
    }

    /// A native repository manager (pacman, apt or dnf).
    pub fn is_native(&self) -> bool {
        matches!(self, BackendId::Pacman | BackendId::Apt | BackendId::Dnf)
    }

    /// Whether a full upgrade through this backend also upgrades the native
    /// repositories (an AUR helper runs the equivalent of a sysupgrade).
    pub fn covers_sysupgrade(&self) -> bool {
        matches!(self, BackendId::Aur)
    }

    /// Order used when several backends provide a package with the same name.
    pub fn priority(&self) -> u8 {
        match self {
            BackendId::Pacman => 10,
            BackendId::Apt => 10,
            BackendId::Dnf => 10,
            BackendId::Aur => 20,
            BackendId::Flatpak => 30,
            BackendId::Custom(_) => 50,
        }
    }
}

impl fmt::Display for BackendId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Available for installation (not currently installed).
    Available,
    /// Installed; used by the remove picker.
    Installed,
    /// An update is available from `from`.
    Upgrade { from: String },
    /// The synthetic "ALL" entry in the update picker.
    Marker,
}

impl Status {
    pub fn code(&self) -> String {
        match self {
            Status::Available => "a".to_string(),
            Status::Installed => "i".to_string(),
            Status::Upgrade { from } => format!("u:{}", sanitize_field(from)),
            Status::Marker => "m".to_string(),
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "a" => Some(Status::Available),
            "i" => Some(Status::Installed),
            "m" => Some(Status::Marker),
            other if other.starts_with("u:") => Some(Status::Upgrade {
                from: sanitize_field(&other[2..]),
            }),
            _ => None,
        }
    }

    /// Label used by the machine-readable (`--json`) package objects.
    pub fn json_label(&self) -> String {
        match self {
            Status::Available => "available".to_string(),
            Status::Installed => "installed".to_string(),
            Status::Upgrade { from } if !from.is_empty() => format!("update:{from}"),
            Status::Upgrade { .. } => "update".to_string(),
            Status::Marker => "all".to_string(),
        }
    }

    pub fn is_installed(&self) -> bool {
        matches!(self, Status::Installed | Status::Upgrade { .. })
    }
}

#[derive(Clone, Debug)]
pub struct Package {
    pub key: String,
    pub name: String,
    pub version: String,
    pub backend: BackendId,
    /// Repository / origin (e.g. `extra`, `aur`, `flathub`, `main`).
    pub repo: String,
    /// Installation scope for backends that have one (`system` / `user`).
    pub scope: String,
    pub status: Status,
    pub installed_version: Option<String>,
    pub description: String,
    pub url: String,
    pub download_size: u64,
    pub installed_size: u64,
    pub deps: Vec<String>,
    pub provides: Vec<String>,
    pub license: String,
    pub arch: String,
    pub packager: String,
    pub build_date: i64,
    /// Free-form extra lines shown in the info card, e.g. `AUR URL`.
    pub extra: Vec<(String, String)>,
}

impl PartialEq for Package {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl Eq for Package {}

impl Hash for Package {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key.hash(state);
    }
}

impl Package {
    pub fn new(
        backend: BackendId,
        repo: impl Into<String>,
        scope: impl Into<String>,
        name: impl Into<String>,
        version: impl Into<String>,
    ) -> Self {
        let repo = repo.into();
        let scope = scope.into();
        let name = name.into();
        let key = crate::key::make(&backend, &repo, &scope, &name);
        Self {
            key,
            name,
            version: version.into(),
            backend,
            repo,
            scope,
            status: Status::Available,
            installed_version: None,
            description: String::new(),
            url: String::new(),
            download_size: 0,
            installed_size: 0,
            deps: Vec::new(),
            provides: Vec::new(),
            license: String::new(),
            arch: String::new(),
            packager: String::new(),
            build_date: 0,
            extra: Vec::new(),
        }
    }

    /// The synthetic "update everything" entry.
    pub fn all_marker() -> Self {
        let mut pkg = Package::new(BackendId::Pacman, "", "", "ALL", "");
        pkg.key = "__all__".to_string();
        pkg.status = Status::Marker;
        pkg.description =
            "Update every package that has an update available across all backends".to_string();
        pkg
    }

    pub fn is_all_marker(&self) -> bool {
        self.key == "__all__"
    }

    pub fn is_installed(&self) -> bool {
        self.status.is_installed()
    }

    /// The first value stored under an `extra` key, if any.
    pub fn extra_value(&self, key: &str) -> Option<&str> {
        self.extra
            .iter()
            .find(|(stored, _)| stored == key)
            .map(|(_, value)| value.as_str())
    }

    pub fn app_id(&self) -> Option<&str> {
        self.extra_value(EXTRA_APP_ID)
    }

    pub fn branch(&self) -> Option<&str> {
        self.extra_value(EXTRA_BRANCH)
    }

    pub fn installation(&self) -> Option<&str> {
        self.extra_value(EXTRA_INSTALLATION)
    }

    /// How the version is shown in lists and the confirmation table.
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
            BackendId::Custom(_) => self.backend.label().to_string(),
        }
    }

    /// Human readable list line (used by the selection table and `fzpm list`).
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Package {
        let mut pkg = Package::new(BackendId::Pacman, "extra", "", "neovim", "0.12.6-1");
        pkg.status = Status::Upgrade {
            from: "0.12.5-1".into(),
        };
        pkg.installed_version = Some("0.12.5-1".into());
        pkg.description = "Fork of Vim".into();
        pkg.url = "https://neovim.io".into();
        pkg.download_size = 6_000_000;
        pkg.installed_size = 30_000_000;
        pkg.deps = vec!["glibc".into(), "libuv".into()];
        pkg.provides = vec!["nvim".into()];
        pkg.license = "Apache-2.0".into();
        pkg.arch = "x86_64".into();
        pkg.packager = "Someone".into();
        pkg.build_date = 1_700_000_000;
        pkg.extra.push(("AUR URL".into(), "https://example".into()));
        pkg
    }

    #[test]
    fn record_roundtrip() {
        let pkg = sample();
        let line = pkg.record_line();
        let parsed = Package::from_record(&line).expect("record parses");
        assert_eq!(parsed.key, pkg.key);
        assert_eq!(parsed.status, pkg.status);
        assert_eq!(parsed.deps, pkg.deps);
        assert_eq!(parsed.extra, pkg.extra);
    }

    #[test]
    fn tab_in_fields_is_sanitized() {
        let mut pkg = sample();
        pkg.description = "a\tb\nc".into();
        let line = pkg.record_line();
        let parsed = Package::from_record(&line).unwrap();
        assert_eq!(parsed.description, "a b c");
    }

    #[test]
    fn version_labels_cover_update_and_unknown() {
        let mut pkg = sample();
        assert_eq!(pkg.version_label(), "0.12.5-1 → 0.12.6-1");
        pkg.status = Status::Available;
        assert_eq!(pkg.version_label(), "0.12.6-1");
        pkg.version.clear();
        assert_eq!(pkg.version_label(), "?");
        pkg.status = Status::Upgrade { from: "1.0".into() };
        assert_eq!(pkg.version_label(), "1.0");
    }

    #[test]
    fn extra_values_are_looked_up_by_name() {
        let pkg = sample();
        assert_eq!(pkg.extra_value("AUR URL"), Some("https://example"));
        assert_eq!(pkg.extra_value("missing"), None);
        assert_eq!(pkg.branch(), None);
    }

    #[test]
    fn display_contains_identity() {
        let pkg = sample();
        let display = pkg.display();
        assert!(display.contains("neovim"));
        assert!(display.contains("0.12.5-1 → 0.12.6-1"));
        assert!(display.contains("[extra]"));
    }

    #[test]
    fn display_keeps_columns_aligned_for_long_values() {
        let mut short = sample();
        short.name = "x".into();
        short.version = "1".into();
        let mut long = sample();
        long.name = "a-very-long-package-name-that-needs-truncation".into();
        long.version = "1:2.0-1ubuntu1~24.04.1".into();
        let column = |line: String| {
            let byte = line.find('[').expect("source column");
            line[..byte].chars().count()
        };
        assert_eq!(column(short.display()), column(long.display()));
        assert!(long.display().contains('…'));
        assert!(long.display().contains("[extra]"));
    }

    #[test]
    fn unknown_update_source_has_a_valid_label_and_no_dangling_arrow() {
        let mut pkg = sample();
        pkg.status = Status::Upgrade {
            from: String::new(),
        };
        pkg.version = "2.0".into();
        assert_eq!(pkg.status.json_label(), "update");
        let display = pkg.display();
        assert!(!display.contains('→'), "{display}");
        assert!(display.contains("2.0"), "{display}");
    }

    #[test]
    fn builtin_backends_are_distinct_from_custom_names() {
        assert!(BackendId::Pacman.is_builtin());
        assert!(BackendId::Aur.is_builtin());
        assert!(BackendId::Flatpak.is_builtin());
        assert!(BackendId::Apt.is_builtin());
        assert!(BackendId::Dnf.is_builtin());
        assert!(!BackendId::Custom("nix".into()).is_builtin());
        assert!(!BackendId::parse("nix").unwrap().is_builtin());
        assert!(BackendId::parse("debian").unwrap().is_builtin());
    }

    #[test]
    fn only_canonical_prefixes_pin_a_backend() {
        assert_eq!(
            BackendId::parse_canonical("pacman"),
            Some(BackendId::Pacman)
        );
        assert_eq!(BackendId::parse_canonical("aur"), Some(BackendId::Aur));
        assert_eq!(
            BackendId::parse_canonical("flatpak"),
            Some(BackendId::Flatpak)
        );
        assert_eq!(BackendId::parse_canonical("apt"), Some(BackendId::Apt));
        assert_eq!(BackendId::parse_canonical("dnf"), Some(BackendId::Dnf));
        assert_eq!(BackendId::parse_canonical("rpm"), None);
        assert_eq!(BackendId::parse_canonical("debian"), None);
        assert_eq!(BackendId::parse_canonical("AMD64"), None);
    }

    #[test]
    fn status_json_labels_are_stable() {
        assert_eq!(Status::Available.json_label(), "available");
        assert_eq!(Status::Installed.json_label(), "installed");
        assert_eq!(Status::Marker.json_label(), "all");
        assert_eq!(
            Status::Upgrade { from: "1.0".into() }.json_label(),
            "update:1.0"
        );
    }

    #[test]
    fn index_line_is_name_and_key() {
        let pkg = sample();
        let line = pkg.index_line();
        let fields: Vec<&str> = line.split('\t').collect();
        assert_eq!(fields.len(), 2, "index line: {line:?}");
        assert_eq!(fields[0], "neovim");
        assert_eq!(fields[1], pkg.key);
        assert!(!line.contains("Fork of Vim"), "the list shows names only");
        assert!(!line.contains("[extra]"));
    }

    #[test]
    fn duplicate_keys_differ_by_repo() {
        let a = Package::new(BackendId::Pacman, "core", "", "foo", "1");
        let b = Package::new(BackendId::Pacman, "extra", "", "foo", "1");
        assert_ne!(a.key, b.key);
    }
}
