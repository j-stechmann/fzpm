// SPDX-License-Identifier: GPL-2.0-only

pub mod apt;
pub mod aur;
pub mod dnf;
pub mod flatpak;
pub mod pacman;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Instant;

use crate::cache::Mode;
use crate::cancel::{self, CancelToken};
use crate::error::{AppError, Result};
use crate::model::{BackendId, BackendStat, Package};
use crate::util::{command_exists, env_flag, run_capture_env};

#[derive(Clone, Debug)]
pub struct Config {
    pub pacman_db: PathBuf,
    pub pacman_cmd: String,
    pub checkupdates_cmd: String,
    pub aur_helper: Option<String>,
    pub flatpak_cmd: String,
    pub apt_get: String,
    pub apt_list: String,
    pub apt_lists: PathBuf,
    pub dpkg_status: PathBuf,
    pub dnf_cmd: String,
    pub no_sudo: bool,
    /// Ask for confirmation before acting (otherwise actions proceed directly).
    pub confirm: bool,
    /// When set, only these backend ids are used.
    pub enabled: Option<Vec<BackendId>>,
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
                    let id = BackendId::parse(part)
                        .filter(BackendId::is_builtin)
                        .ok_or_else(|| {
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
            pacman_db,
            pacman_cmd: std::env::var("FZPM_PACMAN_CMD").unwrap_or_else(|_| "pacman".into()),
            checkupdates_cmd: std::env::var("FZPM_CHECKUPDATES_CMD")
                .unwrap_or_else(|_| "checkupdates".into()),
            aur_helper,
            flatpak_cmd: std::env::var("FZPM_FLATPAK_CMD").unwrap_or_else(|_| "flatpak".into()),
            apt_get: std::env::var("FZPM_APT_GET").unwrap_or_else(|_| "apt-get".into()),
            apt_list: std::env::var("FZPM_APT_LIST").unwrap_or_else(|_| "apt".into()),
            apt_lists: std::env::var_os("FZPM_APT_LISTS")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/var/lib/apt/lists")),
            dpkg_status: std::env::var_os("FZPM_DPKG_STATUS")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/var/lib/dpkg/status")),
            dnf_cmd: std::env::var("FZPM_DNF_CMD").unwrap_or_else(|_| "dnf".into()),
            no_sudo: env_flag("FZPM_NO_SUDO") || env_flag("FZPM_NO_ROOT"),
            confirm: env_flag("FZPM_CONFIRM"),
            enabled,
        })
    }

    pub fn allows(&self, id: &BackendId) -> bool {
        match &self.enabled {
            Some(list) => list.contains(id),
            None => true,
        }
    }

    pub fn aur_helper_name(&self) -> Option<String> {
        self.aur_helper.as_ref().map(|helper| {
            PathBuf::from(helper)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| helper.clone())
        })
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    Update,
    Remove,
}

impl Action {
    pub fn verb(&self) -> &'static str {
        match self {
            Action::Install => "install",
            Action::Update => "update",
            Action::Remove => "remove",
        }
    }
}

/// A metadata refresh that must run before a backend can list fresh data.
///
/// Backends whose listing command already contacts the network (flatpak,
/// AUR helpers, pacman's `checkupdates`) return `None`. Backends that need
/// root to refresh use this so the flow can decide whether to ask for sudo.
#[derive(Clone, Debug)]
pub struct RefreshRequest {
    pub backend: BackendId,
    pub label: String,
    pub argv: Vec<String>,
    pub needs_root: bool,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub backend: BackendId,
    pub label: String,
    pub argv: Vec<String>,
    /// The command needs root privileges.
    pub sudo: bool,
    /// Credentials must be primed (true for AUR helpers that invoke sudo
    /// internally even though the helper itself runs as the user).
    pub needs_auth: bool,
    pub env: Vec<(String, String)>,
}

impl Plan {
    pub fn new(backend: BackendId, label: impl Into<String>, argv: Vec<String>) -> Self {
        Self {
            backend,
            label: label.into(),
            argv,
            sudo: false,
            needs_auth: false,
            env: Vec::new(),
        }
    }

    /// The plan itself must run as root and needs credentials primed.
    pub fn requiring_root(mut self) -> Self {
        self.sudo = true;
        self.needs_auth = true;
        self
    }

    /// The plan runs as the user but invokes sudo internally (AUR helpers).
    pub fn requiring_auth(mut self) -> Self {
        self.needs_auth = true;
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Whether running this plan may require sudo credentials.
    pub fn needs_credentials(&self) -> bool {
        self.sudo || self.needs_auth
    }
}

pub trait Backend: Send + Sync {
    fn id(&self) -> BackendId;
    fn is_available(&self) -> bool;
    /// Stream every package relevant to `mode` through `sink`.
    fn list(&self, mode: Mode, sink: &mut dyn FnMut(Package))
    -> std::result::Result<usize, String>;
    /// Build the commands for `action`.
    ///
    /// `remove_deps` asks removal plans to also clean up dependencies that are
    /// no longer needed. Backends that have no such concept ignore it.
    fn plans(
        &self,
        action: Action,
        packages: &[Package],
        all: bool,
        remove_deps: bool,
    ) -> std::result::Result<Vec<Plan>, String>;

    /// A refresh that requires root before `list` can return fresh data.
    /// Rootless refreshes belong inside `list`; this is only for the cases
    /// where the package manager would otherwise read a stale local cache.
    fn root_refresh(&self, _mode: Mode) -> Option<RefreshRequest> {
        None
    }

    /// Human-readable explanation of how fresh this backend's data is,
    /// recorded in the cache metadata after a refresh.
    fn metadata_note(&self, _mode: Mode) -> Option<String> {
        None
    }

    /// Whether `list` fell back to the system's existing metadata because a
    /// rootless refresh it attempted failed.
    ///
    /// This is distinct from [`Self::root_refresh`]: privilege is not the
    /// issue, but an empty result built from the fallback is still not a
    /// current answer. A backend that never attempted a refresh (for example
    /// because `checkupdates` is not installed and the privileged path handles
    /// it) reports `false` and leaves the decision to the refresh policy.
    fn metadata_failed(&self, _mode: Mode) -> bool {
        false
    }
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum RefreshMsg {
    Package(Package),
    Done {
        backend: BackendId,
        count: usize,
        error: Option<String>,
        duration_ms: u64,
    },
    AllDone,
}

pub struct RefreshResult {
    pub packages: Vec<Package>,
    pub stats: Vec<BackendStat>,
    pub errors: Vec<String>,
}

#[derive(Clone)]
pub struct Manager {
    backends: Vec<Arc<dyn Backend>>,
    /// Runtime configuration, including any explicit backend filter.
    pub config: Config,
}

/// Construct a backend when it is enabled and installed, then register it.
fn register_backend<B, F>(
    config: &Config,
    id: BackendId,
    make: F,
    backends: &mut Vec<Arc<dyn Backend>>,
) where
    B: Backend + 'static,
    F: FnOnce(Config) -> B,
{
    if !config.allows(&id) {
        return;
    }
    let backend = make(config.clone());
    if backend.is_available() {
        backends.push(Arc::new(backend));
    }
}

impl Manager {
    pub fn detect(config: Config) -> Self {
        let mut backends: Vec<Arc<dyn Backend>> = Vec::new();
        let cfg = config.clone();
        register_backend(&cfg, BackendId::Pacman, pacman::Pacman::new, &mut backends);
        register_backend(&cfg, BackendId::Aur, aur::Aur::new, &mut backends);
        register_backend(
            &cfg,
            BackendId::Flatpak,
            flatpak::Flatpak::new,
            &mut backends,
        );
        register_backend(&cfg, BackendId::Apt, apt::Apt::new, &mut backends);
        register_backend(&cfg, BackendId::Dnf, dnf::Dnf::new, &mut backends);
        backends.sort_by_key(|b| b.id().priority());
        Self { backends, config }
    }

    pub fn ids(&self) -> Vec<BackendId> {
        self.backends.iter().map(|b| b.id()).collect()
    }

    pub fn labels(&self) -> Vec<String> {
        self.backends
            .iter()
            .map(|b| b.id().label().to_string())
            .collect()
    }

    pub fn has(&self, id: &BackendId) -> bool {
        self.backends.iter().any(|b| &b.id() == id)
    }

    /// Whether this manager will handle `id`: enabled by the filter and
    /// detected on this system.
    pub fn allows(&self, id: &BackendId) -> bool {
        self.config.allows(id) && self.has(id)
    }

    /// Backends explicitly requested through the command line or environment
    /// but not installed on this system. Detection skips them; callers can
    /// warn instead of silently narrowing a multi-backend request.
    pub fn unavailable_enabled(&self) -> Vec<BackendId> {
        self.config
            .enabled
            .as_ref()
            .map(|list| list.iter().filter(|id| !self.has(id)).cloned().collect())
            .unwrap_or_default()
    }

    /// Whether a cache key (`backend:repo:...`) belongs to a backend this
    /// manager will handle. Only the synthetic `__all__` row lacks a backend
    /// prefix; malformed keys are hidden rather than bypassing the filter.
    pub fn allows_key(&self, key: &str) -> bool {
        if key == "__all__" {
            return true;
        }
        key.split_once(':')
            .and_then(|(prefix, _)| BackendId::parse(prefix))
            .is_some_and(|id| self.allows(&id))
    }

    /// Whether every backend this invocation handles has a fresh statistic in
    /// one coherent snapshot.
    ///
    /// This keeps an empty but successfully refreshed cache usable under
    /// `--no-refresh`. A failed or preserved attempt is not coverage: an empty
    /// index from a failed backend must be rebuilt or reported as missing, not
    /// mistaken for a valid empty result.
    pub fn cache_has_backends(&self, mode: Mode) -> bool {
        let state = crate::cache::snapshot_state(mode);
        state.coherent
            && state
                .meta
                .as_ref()
                .is_some_and(|meta| self.backends_are_fresh(meta))
    }

    /// Whether every enabled backend has a fresh statistic in this snapshot.
    pub(crate) fn backends_are_fresh(&self, meta: &crate::cache::CacheMeta) -> bool {
        let ids = self.ids();
        !ids.is_empty()
            && ids.iter().all(|id| {
                meta.backends
                    .iter()
                    .any(|stat| stat.backend == id.as_str() && stat.is_fresh())
            })
    }

    /// Whether cached data for this invocation's backends was refreshed under
    /// the current generation.
    ///
    /// A snapshot can contain rows for disabled or unavailable backends. Those
    /// are ignored here; re-enabling such a backend leaves its old rows with
    /// only a preserved statistic, so the cache becomes stale and is rebuilt
    /// before the rows are trusted again. A backend that failed its last
    /// refresh does not count as fresh either, so another invocation retries
    /// it.
    pub fn is_stale(&self, mode: Mode) -> bool {
        self.is_stale_report(&crate::cache::snapshot_state(mode))
    }

    pub(crate) fn is_stale_report(&self, state: &crate::cache::SnapshotState) -> bool {
        if !state.has_data {
            return false;
        }
        if !state.coherent || state.generation_stale {
            return true;
        }
        let Some(meta) = &state.meta else {
            return true;
        };
        let present: std::collections::HashSet<&str> = meta
            .backends
            .iter()
            .filter(|stat| stat.is_fresh())
            .map(|stat| stat.backend.as_str())
            .collect();
        self.ids().iter().any(|id| !present.contains(id.as_str()))
    }

    pub(crate) fn is_stale_report_deep(&self, report: &crate::cache::SnapshotReport) -> bool {
        if !report.has_data {
            return false;
        }
        if !report.coherent || report.generation_stale {
            return true;
        }
        let Some(meta) = &report.meta else {
            return true;
        };
        let present: std::collections::HashSet<&str> = meta
            .backends
            .iter()
            .filter(|stat| stat.is_fresh())
            .map(|stat| stat.backend.as_str())
            .collect();
        self.ids().iter().any(|id| !present.contains(id.as_str()))
    }

    pub(crate) fn metadata_is_stale_in(&self, meta: &crate::cache::CacheMeta) -> bool {
        self.ids().iter().any(|id| {
            meta.backends
                .iter()
                .find(|stat| stat.backend == id.as_str())
                .is_some_and(BackendStat::metadata_is_stale)
        })
    }

    /// Whether a backend in this view was listed without its required
    /// privileged metadata refresh.
    ///
    /// This is deliberately separate from [`Self::is_stale`]: automatic
    /// rebuilds are allowed to reuse the system's existing metadata and still
    /// display cached rows, but an empty update result must not be presented
    /// as current when that metadata was skipped or failed.
    pub fn metadata_is_stale(&self, mode: Mode) -> bool {
        let Some(meta) = crate::cache::load_meta(mode) else {
            return false;
        };
        self.ids().iter().any(|id| {
            meta.backends
                .iter()
                .find(|stat| stat.backend == id.as_str())
                .is_some_and(BackendStat::metadata_is_stale)
        })
    }

    /// Refreshes that need root before this mode's cache can be fresh.
    pub fn root_refreshes(&self, mode: Mode) -> Vec<RefreshRequest> {
        self.backends
            .iter()
            .filter_map(|backend| backend.root_refresh(mode))
            .collect()
    }

    /// How fresh the backend's data is after a refresh (for cache metadata).
    pub fn metadata_note(&self, id: &BackendId, mode: Mode) -> Option<String> {
        self.backends
            .iter()
            .find(|backend| &backend.id() == id)
            .and_then(|backend| backend.metadata_note(mode))
    }

    /// Whether a rootless metadata refresh attempted by this backend failed
    /// and fell back to the system's existing metadata.
    pub fn metadata_failed(&self, id: &BackendId, mode: Mode) -> bool {
        self.backends
            .iter()
            .find(|backend| &backend.id() == id)
            .is_some_and(|backend| backend.metadata_failed(mode))
    }

    /// Used for unresolved explicit package names: prefer a native repository
    /// manager, then the AUR helper (which can resolve both repos and AUR),
    /// then flatpak.
    pub fn primary_backend(&self, name: &str) -> Option<BackendId> {
        for id in [BackendId::Pacman, BackendId::Apt, BackendId::Dnf] {
            if self.has(&id) {
                return Some(id);
            }
        }
        if self.has(&BackendId::Aur) {
            return Some(BackendId::Aur);
        }
        if name.contains('.') && self.has(&BackendId::Flatpak) {
            return Some(BackendId::Flatpak);
        }
        self.backends.first().map(|b| b.id())
    }

    pub fn refresh_blocking(&self, mode: Mode) -> RefreshResult {
        let (tx, rx) = mpsc::channel();
        let handle = self.spawn_refresh(mode, tx);
        let mut result = RefreshResult {
            packages: Vec::new(),
            stats: Vec::new(),
            errors: Vec::new(),
        };
        for msg in rx {
            match msg {
                RefreshMsg::Package(pkg) => result.packages.push(pkg),
                RefreshMsg::Done {
                    backend,
                    count,
                    error,
                    duration_ms,
                } => {
                    if let Some(err) = &error {
                        result.errors.push(format!("{}: {}", backend, err));
                    }
                    result.stats.push(BackendStat {
                        backend: backend.as_str().to_string(),
                        count,
                        duration_ms,
                        error,
                        note: None,
                        preserved: false,
                        metadata_stale: false,
                    });
                }
                RefreshMsg::AllDone => break,
            }
        }
        let _ = handle.join();
        result
    }

    /// Start refreshing in the background. Emits `Package` messages as each
    /// backend produces them and a final `Done` per backend and `AllDone`.
    pub fn spawn_refresh(&self, mode: Mode, tx: Sender<RefreshMsg>) -> thread::JoinHandle<()> {
        self.spawn_refresh_inner(mode, tx, None)
    }

    /// Start a refresh that can be stopped through `cancel`.
    ///
    /// Every backend runs in its own thread with `cancel` installed as the
    /// thread's cancellation scope. Package-manager commands on that thread
    /// are then spawned in a killable process group, so cancelling stops
    /// metadata downloads instead of leaving them running after the picker.
    pub fn spawn_refresh_cancellable(
        &self,
        mode: Mode,
        tx: Sender<RefreshMsg>,
        cancel: CancelToken,
    ) -> thread::JoinHandle<()> {
        self.spawn_refresh_inner(mode, tx, Some(cancel))
    }

    fn spawn_refresh_inner(
        &self,
        mode: Mode,
        tx: Sender<RefreshMsg>,
        cancel: Option<CancelToken>,
    ) -> thread::JoinHandle<()> {
        let backends = self.backends.clone();
        thread::spawn(move || {
            let mut handles = Vec::new();
            for backend in backends {
                let tx = tx.clone();
                let cancel = cancel.clone();
                handles.push(thread::spawn(move || {
                    let started = Instant::now();
                    let mut count = 0usize;
                    let collect = |count: &mut usize, tx: &Sender<RefreshMsg>| {
                        backend.list(mode, &mut |pkg| {
                            *count += 1;
                            let _ = tx.send(RefreshMsg::Package(pkg));
                        })
                    };
                    let result = match cancel {
                        Some(token) => cancel::with_token(token, || collect(&mut count, &tx)),
                        None => collect(&mut count, &tx),
                    };
                    let (count, error) = match result {
                        Ok(n) => (n, None),
                        Err(err) => (count, Some(err)),
                    };
                    let _ = tx.send(RefreshMsg::Done {
                        backend: backend.id(),
                        count,
                        error,
                        duration_ms: started.elapsed().as_millis() as u64,
                    });
                }));
            }
            for handle in handles {
                let _ = handle.join();
            }
            let _ = tx.send(RefreshMsg::AllDone);
        })
    }

    pub fn plans(
        &self,
        action: Action,
        packages: &[Package],
        all: bool,
        remove_deps: bool,
    ) -> Result<Vec<Plan>> {
        let aur_available = self.has(&BackendId::Aur);
        let mut plans = Vec::new();
        for backend in &self.backends {
            let id = backend.id();
            let subset: Vec<Package> = packages
                .iter()
                .filter(|p| p.backend == id)
                .cloned()
                .collect();
            if all {
                // `ALL` means a full upgrade. A paru/yay sysupgrade already
                // covers official repository packages, so skip the redundant
                // pacman -Syu when the AUR helper is available.
                if id == BackendId::Pacman && aur_available {
                    continue;
                }
            } else if subset.is_empty() {
                continue;
            }
            let mut produced = backend
                .plans(action, &subset, all, remove_deps)
                .map_err(|e| {
                    let already_named = e.starts_with(id.as_str()) || e.starts_with(id.label());
                    AppError::new(if already_named {
                        e
                    } else {
                        format!("{}: {}", id, e)
                    })
                })?;
            plans.append(&mut produced);
        }
        Ok(plans)
    }
}

/// Helper for explicit package names that are not in the cache. They are
/// handed to the primary backend as-is, and the plan only uses `name`.
pub fn synthetic_package(backend: BackendId, name: &str, action: Action) -> Package {
    let mut pkg = Package::new(backend, "", "", name, "");
    pkg.status = match action {
        Action::Remove => crate::model::Status::Installed,
        Action::Update => crate::model::Status::Upgrade {
            from: String::new(),
        },
        Action::Install => crate::model::Status::Available,
    };
    pkg
}

/// Run `program` and return its stdout, or a message that names the failed
/// command and includes the manager's stderr.
pub(crate) fn run_text(program: &str, args: &[&str]) -> std::result::Result<String, String> {
    run_text_env(program, args, &[])
}

pub(crate) fn run_text_env(
    program: &str,
    args: &[&str],
    envs: &[(&str, String)],
) -> std::result::Result<String, String> {
    let owned: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let output = run_capture_env(program, &owned, envs).map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(command_failure(
            program,
            args,
            &output.status,
            &output.stderr,
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Whether status-1 stderr contains only benign warnings.
///
/// pacman can exit 1 with a configuration warning when there are no updates.
/// Anything that is not clearly a `warning:` line (`error:`, `failed:`,
/// `fatal:`, arbitrary text) is a real failure.
pub(crate) fn stderr_is_benign(stderr: &[u8]) -> bool {
    String::from_utf8_lossy(stderr)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .all(|line| {
            let line = line.trim_start();
            let line = line.strip_prefix(":: ").unwrap_or(line);
            let line = line.to_ascii_lowercase();
            line.starts_with("warning:") || line.starts_with("warning ")
        })
}

/// A failure message that always names the command and its status, even when
/// the manager wrote nothing to stderr.
pub(crate) fn command_failure(
    program: &str,
    args: &[&str],
    status: &std::process::ExitStatus,
    stderr: &[u8],
) -> String {
    let detail = String::from_utf8_lossy(stderr).trim().to_string();
    if detail.is_empty() {
        format!("{program} {} failed ({status})", args.join(" "))
    } else {
        format!("{program} {} failed: {detail}", args.join(" "))
    }
}

/// Sorted, de-duplicated package names for a backend plan.
pub(crate) fn unique_names(packages: &[Package]) -> Vec<String> {
    let mut names: Vec<String> = packages.iter().map(|pkg| pkg.name.clone()).collect();
    names.sort();
    names.dedup();
    names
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
            pacman_db: PathBuf::from("/tmp"),
            pacman_cmd: "pacman".into(),
            checkupdates_cmd: "checkupdates".into(),
            aur_helper: Some("/usr/bin/paru".into()),
            flatpak_cmd: "flatpak".into(),
            apt_get: "apt-get".into(),
            apt_list: "apt".into(),
            apt_lists: PathBuf::from("/tmp"),
            dpkg_status: PathBuf::from("/tmp/status"),
            dnf_cmd: "dnf".into(),
            no_sudo: false,
            confirm: false,
            enabled: None,
        };
        assert!(cfg.allows(&BackendId::Pacman));
        assert_eq!(cfg.aur_helper_name().as_deref(), Some("paru"));

        let restricted = Config {
            enabled: Some(vec![BackendId::Apt]),
            ..cfg
        };
        assert!(restricted.allows(&BackendId::Apt));
        assert!(!restricted.allows(&BackendId::Pacman));

        let no_helper = Config {
            aur_helper: None,
            ..restricted
        };
        assert_eq!(no_helper.aur_helper_name(), None);
    }
}
