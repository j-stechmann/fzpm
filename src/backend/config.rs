// SPDX-License-Identifier: GPL-2.0-only

use std::path::PathBuf;

use crate::error::{AppError, Result};
use crate::model::BackendId;
use crate::util::{command_exists, env_flag};

#[derive(Clone, Debug)]
pub struct GlobalConfig {
    pub no_sudo: bool,
    /// Ask for confirmation before acting (otherwise actions proceed directly).
    pub confirm: bool,
    /// When set, only these backend ids are used.
    pub enabled: Option<Vec<BackendId>>,
}

impl GlobalConfig {
    pub fn allows(&self, id: &BackendId) -> bool {
        match &self.enabled {
            Some(list) => list.contains(id),
            None => true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PacmanConfig {
    pub pacman_db: PathBuf,
    pub pacman_cmd: String,
    pub checkupdates_cmd: String,
}

#[derive(Clone, Debug)]
pub struct AurConfig {
    pub aur_helper: Option<String>,
    /// AUR-built packages live in pacman's local database.
    pub pacman_db: PathBuf,
}

impl AurConfig {
    pub fn aur_helper_name(&self) -> Option<String> {
        self.aur_helper.as_ref().map(|helper| {
            PathBuf::from(helper)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| helper.clone())
        })
    }
}

#[derive(Clone, Debug)]
pub struct FlatpakConfig {
    pub flatpak_cmd: String,
}

#[derive(Clone, Debug)]
pub struct AptConfig {
    pub apt_get: String,
    pub apt_list: String,
    pub apt_lists: PathBuf,
    pub dpkg_status: PathBuf,
}

#[derive(Clone, Debug)]
pub struct DnfConfig {
    pub dnf_cmd: String,
}

/// Runtime configuration, grouped by owner so a backend only sees its own
/// settings.
#[derive(Clone, Debug)]
pub struct Config {
    pub global: GlobalConfig,
    pub pacman: PacmanConfig,
    pub aur: AurConfig,
    pub flatpak: FlatpakConfig,
    pub apt: AptConfig,
    pub dnf: DnfConfig,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let pacman_conf = std::env::var_os("FZPM_PACMAN_CONF")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/etc/pacman.conf"));
        let pacman_db = std::env::var_os("FZPM_DB_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_pacman_db(&pacman_conf));

        let aur_helper = std::env::var("FZPM_AUR_HELPER")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                ["paru", "yay"]
                    .iter()
                    .find(|c| command_exists(c))
                    .map(|c| c.to_string())
            });

        let enabled = match std::env::var("FZPM_BACKENDS") {
            Ok(value) => {
                let mut ids = Vec::new();
                for part in value.split(',') {
                    let part = part.trim();
                    if part.is_empty() {
                        continue;
                    }
                    let id = BackendId::parse(part).ok_or_else(|| {
                        AppError::usage(format!(
                            "unknown backend '{part}' in FZPM_BACKENDS (expected pacman, aur, flatpak, apt or dnf)"
                        ))
                    })?;
                    ids.push(id);
                }
                Some(ids)
            }
            Err(_) => None,
        };

        Ok(Self {
            global: GlobalConfig {
                no_sudo: env_flag("FZPM_NO_SUDO") || env_flag("FZPM_NO_ROOT"),
                confirm: env_flag("FZPM_CONFIRM"),
                enabled,
            },
            pacman: PacmanConfig {
                pacman_db: pacman_db.clone(),
                pacman_cmd: std::env::var("FZPM_PACMAN_CMD").unwrap_or_else(|_| "pacman".into()),
                checkupdates_cmd: std::env::var("FZPM_CHECKUPDATES_CMD")
                    .unwrap_or_else(|_| "checkupdates".into()),
            },
            aur: AurConfig {
                aur_helper,
                pacman_db,
            },
            flatpak: FlatpakConfig {
                flatpak_cmd: std::env::var("FZPM_FLATPAK_CMD").unwrap_or_else(|_| "flatpak".into()),
            },
            apt: AptConfig {
                apt_get: std::env::var("FZPM_APT_GET").unwrap_or_else(|_| "apt-get".into()),
                apt_list: std::env::var("FZPM_APT_LIST").unwrap_or_else(|_| "apt".into()),
                apt_lists: std::env::var_os("FZPM_APT_LISTS")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("/var/lib/apt/lists")),
                dpkg_status: std::env::var_os("FZPM_DPKG_STATUS")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("/var/lib/dpkg/status")),
            },
            dnf: DnfConfig {
                dnf_cmd: std::env::var("FZPM_DNF_CMD").unwrap_or_else(|_| "dnf".into()),
            },
        })
    }

    pub fn allows(&self, id: &BackendId) -> bool {
        self.global.allows(id)
    }

    pub fn aur_helper_name(&self) -> Option<String> {
        self.aur.aur_helper_name()
    }
}

fn default_pacman_db(conf: &std::path::Path) -> PathBuf {
    // Honour DBPath in the active pacman.conf when present.
    if let Ok(text) = std::fs::read_to_string(conf) {
        for line in text.lines() {
            let line = line.trim();
            if let Some(value) = line.strip_prefix("DBPath") {
                let value = value.trim_start_matches([' ', '=']).trim();
                if !value.is_empty() {
                    return PathBuf::from(value);
                }
            }
        }
    }
    PathBuf::from("/var/lib/pacman")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dbpath_is_read_from_pacman_conf() {
        let dir = tempfile::tempdir().unwrap();
        let conf = dir.path().join("pacman.conf");
        std::fs::write(&conf, "[options]\nDBPath = /custom/pacman\n").unwrap();
        assert_eq!(default_pacman_db(&conf), PathBuf::from("/custom/pacman"));

        std::fs::write(&conf, "[options]\nDBPath=/equals\n").unwrap();
        assert_eq!(default_pacman_db(&conf), PathBuf::from("/equals"));

        std::fs::write(&conf, "[options]\nArchitecture = auto\n").unwrap();
        assert_eq!(default_pacman_db(&conf), PathBuf::from("/var/lib/pacman"));

        assert_eq!(
            default_pacman_db(&dir.path().join("missing.conf")),
            PathBuf::from("/var/lib/pacman")
        );
    }

    #[test]
    fn config_allows_and_helper_names() {
        let cfg = Config {
            global: GlobalConfig {
                no_sudo: false,
                confirm: false,
                enabled: None,
            },
            pacman: PacmanConfig {
                pacman_db: PathBuf::from("/tmp"),
                pacman_cmd: "pacman".into(),
                checkupdates_cmd: "checkupdates".into(),
            },
            aur: AurConfig {
                aur_helper: Some("/usr/bin/paru".into()),
                pacman_db: PathBuf::from("/tmp"),
            },
            flatpak: FlatpakConfig {
                flatpak_cmd: "flatpak".into(),
            },
            apt: AptConfig {
                apt_get: "apt-get".into(),
                apt_list: "apt".into(),
                apt_lists: PathBuf::from("/tmp"),
                dpkg_status: PathBuf::from("/tmp/status"),
            },
            dnf: DnfConfig {
                dnf_cmd: "dnf".into(),
            },
        };
        assert!(cfg.allows(&BackendId::Pacman));
        assert_eq!(cfg.aur_helper_name().as_deref(), Some("paru"));

        let restricted = Config {
            global: GlobalConfig {
                enabled: Some(vec![BackendId::Apt]),
                ..cfg.global
            },
            ..cfg
        };
        assert!(restricted.allows(&BackendId::Apt));
        assert!(!restricted.allows(&BackendId::Pacman));

        let no_helper = Config {
            aur: AurConfig {
                aur_helper: None,
                ..restricted.aur
            },
            ..restricted
        };
        assert_eq!(no_helper.aur_helper_name(), None);
    }
}
