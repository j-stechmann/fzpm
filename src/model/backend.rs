// SPDX-License-Identifier: GPL-2.0-only

//! Backend identity, status and refresh statistics.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::util::sanitize_field;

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
}

impl BackendId {
    pub fn as_str(&self) -> &str {
        match self {
            BackendId::Pacman => "pacman",
            BackendId::Aur => "aur",
            BackendId::Flatpak => "flatpak",
            BackendId::Apt => "apt",
            BackendId::Dnf => "dnf",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "pacman" | "arch" => Some(BackendId::Pacman),
            "aur" | "paru" | "yay" => Some(BackendId::Aur),
            "flatpak" => Some(BackendId::Flatpak),
            "apt" | "apt-get" | "debian" => Some(BackendId::Apt),
            "dnf" | "rpm" | "fedora" => Some(BackendId::Dnf),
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
        }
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
