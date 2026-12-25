// SPDX-License-Identifier: GPL-2.0-only

//! The cached update view shared by the full-upgrade summary and the `ALL`
//! preview card so both apply the same freshness and generation rules.

use crate::backend::Manager;
use crate::cache::{self, Mode};
use crate::error::Result;
use crate::model::Package;
use crate::stat::CacheHealth;

/// A single read of the update cache used for both the full-upgrade summary and
/// its warnings.
///
/// Loading the metadata once keeps the displayed rows, the "stale" warning and
/// the "incomplete" warning describing the same snapshot even if another
/// process refreshes the cache concurrently.
pub(crate) struct UpdateCacheState {
    pub(crate) packages: Vec<Package>,
    pub(crate) notice: UpdateCacheNotice,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct UpdateCacheNotice {
    /// A later action invalidated the cached rows, so they are hidden.
    pub(crate) stale: bool,
    /// A backend was listed without its required privileged metadata refresh.
    pub(crate) metadata_stale: bool,
    /// An enabled backend has no current error-free statistic.
    pub(crate) incomplete: bool,
    /// The update cache exists but is not a coherent snapshot, so its rows are
    /// hidden until the full upgrade or a refresh rebuilds it.
    pub(crate) unusable: bool,
}

impl UpdateCacheNotice {
    /// The warning shown by both the full-upgrade summary and the `ALL` card
    /// when cached rows may be stale, partial or hidden.
    pub(crate) fn warning(self) -> Option<&'static str> {
        if self.unusable {
            Some(
                "The cached update list is unusable or incomplete; the full upgrade refreshes metadata itself.",
            )
        } else if self.stale {
            Some(
                "The cached update list is stale because a package action changed the system since it was built; the full upgrade refreshes metadata itself.",
            )
        } else if self.incomplete {
            Some(
                "The cached update list is incomplete because a backend failed or was not refreshed; the full upgrade refreshes metadata itself.",
            )
        } else if self.metadata_stale {
            Some(
                "The cached update list may be out of date because a backend's metadata refresh was skipped or failed; the full upgrade refreshes metadata itself.",
            )
        } else {
            None
        }
    }
}

/// Cached update rows limited to the backends the manager allows.
///
/// A generation mismatch means an action that started a command superseded the
/// whole snapshot, so none of its rows are shown. A failed backend is
/// different: its error statistic makes the view stale for retrying, but rows
/// from the backends that did refresh successfully are still useful. The
/// notice tells the caller which warning to print.
pub(crate) fn update_cache_state(manager: &Manager) -> Result<UpdateCacheState> {
    let Some(snapshot) = cache::load_update_snapshot()? else {
        return Ok(UpdateCacheState {
            packages: Vec::new(),
            notice: UpdateCacheNotice {
                unusable: cache::has_cache_data(Mode::Updates),
                ..UpdateCacheNotice::default()
            },
        });
    };
    let generation = snapshot.generation.clone();
    let meta = snapshot
        .meta
        .expect("a coherent update snapshot has metadata");
    // A generation mismatch always hides the rows, but a snapshot with no
    // rows in the selected view has nothing to hide, so it does not warn.
    let generation_stale = meta.generation != generation || generation != cache::generation();
    let cached = snapshot.packages;
    let stale = generation_stale && cached.iter().any(|pkg| manager.allows(&pkg.backend));
    let ids = manager.ids();
    let health = CacheHealth::new(true, true, generation_stale, Some(&meta));
    let incomplete = !health.missing(&ids).is_empty();
    let metadata_stale = health.any_metadata_stale(&ids);
    let packages = if generation_stale {
        Vec::new()
    } else {
        cached
            .into_iter()
            .filter(|pkg| {
                !pkg.is_all_marker()
                    && manager.allows(&pkg.backend)
                    && health.is_fresh(&pkg.backend)
            })
            .collect()
    };
    Ok(UpdateCacheState {
        packages,
        notice: UpdateCacheNotice {
            stale,
            metadata_stale,
            incomplete,
            unusable: false,
        },
    })
}
