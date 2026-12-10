// SPDX-License-Identifier: GPL-2.0-only

use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Instant;

use crate::cache::Mode;
use crate::cancel::{self, CancelToken};
use crate::error::{AppError, Result};
use crate::model::{BackendId, BackendStat, Package};

use super::api::Backend;
use super::{Action, BackendError, Config, Plan, Preview, RefreshRequest};
use super::{apt, aur, dnf, flatpak, pacman};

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
/// One row of the backend registry: the id it must produce and a constructor
/// that applies the filter, clones the owning config and checks availability.
struct BackendRegistration {
    id: BackendId,
    make: fn(&Config) -> Option<Arc<dyn Backend>>,
}

/// The ordered backend registry. Detection walks this table; the final list is
/// sorted by `BackendId::priority`, exactly as before.
static BACKENDS: &[BackendRegistration] = &[
    BackendRegistration {
        id: BackendId::Pacman,
        make: make_pacman,
    },
    BackendRegistration {
        id: BackendId::Aur,
        make: make_aur,
    },
    BackendRegistration {
        id: BackendId::Flatpak,
        make: make_flatpak,
    },
    BackendRegistration {
        id: BackendId::Apt,
        make: make_apt,
    },
    BackendRegistration {
        id: BackendId::Dnf,
        make: make_dnf,
    },
];

fn make_backend<B, F>(config: &Config, id: BackendId, make: F) -> Option<Arc<dyn Backend>>
where
    B: Backend + 'static,
    F: FnOnce() -> B,
{
    if !config.global.allows(&id) {
        return None;
    }
    let backend = make();
    backend
        .is_available()
        .then(|| Arc::new(backend) as Arc<dyn Backend>)
}

fn make_pacman(config: &Config) -> Option<Arc<dyn Backend>> {
    make_backend(config, BackendId::Pacman, || {
        pacman::Pacman::new(config.pacman.clone())
    })
}

fn make_aur(config: &Config) -> Option<Arc<dyn Backend>> {
    make_backend(config, BackendId::Aur, || aur::Aur::new(config.aur.clone()))
}

fn make_flatpak(config: &Config) -> Option<Arc<dyn Backend>> {
    make_backend(config, BackendId::Flatpak, || {
        flatpak::Flatpak::new(config.flatpak.clone())
    })
}

fn make_apt(config: &Config) -> Option<Arc<dyn Backend>> {
    make_backend(config, BackendId::Apt, || apt::Apt::new(config.apt.clone()))
}

fn make_dnf(config: &Config) -> Option<Arc<dyn Backend>> {
    make_backend(config, BackendId::Dnf, || dnf::Dnf::new(config.dnf.clone()))
}

/// Prefix a backend failure with its id unless the message already names it.
fn plan_error(id: &BackendId, err: BackendError) -> AppError {
    let message = err.message();
    let already_named = message.starts_with(id.as_str()) || message.starts_with(id.label());
    AppError::new(if already_named {
        message.to_string()
    } else {
        format!("{}: {}", id, message)
    })
}

impl Manager {
    pub fn detect(config: Config) -> Self {
        let mut backends: Vec<Arc<dyn Backend>> = Vec::new();
        for registration in BACKENDS {
            if let Some(backend) = (registration.make)(&config) {
                debug_assert_eq!(backend.id().as_str(), registration.id.as_str());
                backends.push(backend);
            }
        }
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
            .global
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
        crate::key::backend(key).is_some_and(|id| self.allows(&id))
    }

    /// Whether every backend this invocation handles has a fresh statistic in
    /// one coherent snapshot.
    ///
    /// This keeps an empty but successfully refreshed cache usable under
    /// `--no-refresh`. A failed or preserved attempt is not coverage: an empty
    /// index from a failed backend must be rebuilt or reported as missing, not
    /// mistaken for a valid empty result.
    pub fn cache_has_backends(&self, mode: Mode) -> Result<bool> {
        let state = crate::cache::Snapshot::read(mode, crate::cache::Validation::Index)?;
        let health = crate::stat::CacheHealth::from_snapshot(&state);
        Ok(state.coherent && health.all_fresh(&self.ids()))
    }

    /// Whether every enabled backend has a fresh statistic in this snapshot.
    pub(crate) fn backends_are_fresh(&self, meta: &crate::cache::CacheMeta) -> bool {
        crate::stat::CacheHealth::from_meta(meta).all_fresh(&self.ids())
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
    pub fn is_stale(&self, mode: Mode) -> Result<bool> {
        let state = crate::cache::Snapshot::read(mode, crate::cache::Validation::Index)?;
        Ok(crate::stat::CacheHealth::from_snapshot(&state).is_stale_for(&self.ids()))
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
        crate::stat::CacheHealth::from_meta(&meta).any_metadata_stale(&self.ids())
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
        if let Some(id) = self
            .backends
            .iter()
            .find(|backend| backend.id().is_native())
            .map(|backend| backend.id())
        {
            return Some(id);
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
                        Err(err) => (count, Some(err.to_string())),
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
        let sysupgrade_covered = self
            .backends
            .iter()
            .any(|backend| backend.id().covers_sysupgrade());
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
                if id == BackendId::Pacman && sysupgrade_covered {
                    continue;
                }
            } else if subset.is_empty() {
                continue;
            }
            let mut produced = backend
                .plans(action, &subset, all, remove_deps)
                .map_err(|err| plan_error(&id, err))?;
            plans.append(&mut produced);
        }
        Ok(plans)
    }
}

/// Build the preview for a package without requiring the backend to be
/// available; the preview path is also a direct diagnostic command.
pub fn preview_for(config: &Config, package: &Package, installed: bool) -> Preview {
    match package.backend {
        BackendId::Pacman => pacman::Pacman::new(config.pacman.clone()).preview(package, installed),
        BackendId::Aur => aur::Aur::new(config.aur.clone()).preview(package, installed),
        BackendId::Flatpak => {
            flatpak::Flatpak::new(config.flatpak.clone()).preview(package, installed)
        }
        BackendId::Apt => apt::Apt::new(config.apt.clone()).preview(package, installed),
        BackendId::Dnf => dnf::Dnf::new(config.dnf.clone()).preview(package, installed),
    }
}

/// Enrich install rows using the backends that understand them.
pub fn resolve_install_details(config: &Config, packages: &mut [Package]) {
    pacman::Pacman::new(config.pacman.clone()).resolve_install_details(packages);
    flatpak::Flatpak::new(config.flatpak.clone()).resolve_install_details(packages);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_errors_preserve_messages_and_prefix_rules() {
        let err = BackendError::new("pacman -Qu failed");
        assert_eq!(err.to_string(), "pacman -Qu failed");
        assert_eq!(err.message(), "pacman -Qu failed");

        let from_string: BackendError = String::from("from string").into();
        assert_eq!(from_string.to_string(), "from string");
        let from_str: BackendError = "from str".into();
        assert_eq!(from_str.to_string(), "from str");

        let app: AppError = err.into();
        assert_eq!(app.message, "pacman -Qu failed");
        assert_eq!(app.code, 1);

        assert_eq!(
            plan_error(&BackendId::Pacman, BackendError::new("pacman exploded")).message,
            "pacman exploded"
        );
        assert_eq!(
            plan_error(&BackendId::Pacman, BackendError::new("something failed")).message,
            "pacman: something failed"
        );
        assert_eq!(
            plan_error(&BackendId::Aur, BackendError::new("paru failed")).message,
            "aur: paru failed"
        );
    }
}
