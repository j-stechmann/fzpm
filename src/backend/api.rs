// SPDX-License-Identifier: GPL-2.0-only

use crate::cache::Mode;
use crate::model::{BackendId, Package};

use super::{Action, BackendError, Plan, Preview, RefreshRequest};

pub trait Backend: Send + Sync {
    fn id(&self) -> BackendId;
    fn is_available(&self) -> bool;
    fn list_available(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, BackendError>;
    fn list_installed(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, BackendError>;
    fn list_updates(
        &self,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, BackendError>;
    /// Stream every package relevant to `mode` through `sink`.
    fn list(
        &self,
        mode: Mode,
        sink: &mut dyn FnMut(Package),
    ) -> std::result::Result<usize, BackendError> {
        match mode {
            Mode::Available => self.list_available(sink),
            Mode::Installed => self.list_installed(sink),
            Mode::Updates => self.list_updates(sink),
        }
    }

    /// The manager command that renders this package's info card.
    fn preview(&self, _package: &Package, _installed: bool) -> Preview {
        Preview::None
    }

    /// Fill in the version/source the manager would actually install.
    fn resolve_install_details(&self, _packages: &mut [Package]) {}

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
    ) -> std::result::Result<Vec<Plan>, BackendError>;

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
