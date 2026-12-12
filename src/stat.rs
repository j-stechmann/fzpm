// SPDX-License-Identifier: GPL-2.0-only

//! One definition of cache freshness.
//!
//! A cache snapshot is described by its metadata plus three integrity flags:
//! whether any data exists, whether the parts are coherent, and whether the
//! generation token predates an action. Callers used to re-implement the same
//! "is this backend fresh" and "is this view stale" loops in the manager, flow,
//! picker and cache modules. This type keeps those rules in one place.

use std::collections::HashSet;

use crate::cache::{CacheMeta, Snapshot};
use crate::model::{BackendId, BackendStat};

/// Inputs for one backend statistic after a refresh.
pub struct StatInput {
    pub backend: BackendId,
    pub count: usize,
    pub duration_ms: u64,
    pub error: Option<String>,
    /// Backend-specific note from `Backend::metadata_note`.
    pub note: Option<String>,
    /// A rootless metadata refresh was attempted and fell back.
    pub metadata_failed: bool,
    /// A privileged metadata refresh was required for this mode.
    pub needs_root_refresh: bool,
    /// The privileged refresh actually succeeded.
    pub root_refreshed: bool,
}

/// Build the statistic recorded after a refresh.
///
/// This is shared by the synchronous refresh path and the picker's streaming
/// writer so both describe freshness identically.
pub fn build_stat(input: StatInput) -> BackendStat {
    let mut note = input.note;
    let mut metadata_stale = false;
    if input.root_refreshed {
        note = Some(refresh_note_for(input.backend.as_str()));
    } else if input.metadata_failed {
        metadata_stale = true;
        if note.is_none() {
            note = Some("metadata not refreshed (failed)".to_string());
        }
    }
    if input.needs_root_refresh && !input.root_refreshed {
        metadata_stale = true;
        let suffix = "metadata not refreshed (needs sudo or failed)";
        note = Some(match note {
            Some(existing) => format!("{existing}; {suffix}"),
            None => suffix.to_string(),
        });
    }
    // Keep the note even when the listing failed: it explains whether the
    // backend's metadata was refreshed, and callers render it next to the
    // error instead of dropping one of the two diagnostics.
    BackendStat {
        backend: input.backend.as_str().to_string(),
        count: input.count,
        duration_ms: input.duration_ms,
        error: input.error,
        note,
        preserved: false,
        metadata_stale,
    }
}

pub(crate) fn refresh_note_for(backend: &str) -> String {
    match backend {
        "pacman" => "fresh via pacman -Sy (sudo)",
        "apt" => "fresh via apt-get update (sudo)",
        "dnf" => "fresh via dnf makecache --refresh (sudo)",
        _ => "fresh via a privileged metadata refresh",
    }
    .to_string()
}

#[derive(Clone, Copy, Debug)]
pub struct CacheHealth<'a> {
    has_data: bool,
    coherent: bool,
    generation_stale: bool,
    meta: Option<&'a CacheMeta>,
}

impl<'a> CacheHealth<'a> {
    pub fn new(
        has_data: bool,
        coherent: bool,
        generation_stale: bool,
        meta: Option<&'a CacheMeta>,
    ) -> Self {
        Self {
            has_data,
            coherent,
            generation_stale,
            meta,
        }
    }

    /// Health from a metadata record known to be the current snapshot.
    pub fn from_meta(meta: &'a CacheMeta) -> Self {
        Self::new(true, true, false, Some(meta))
    }

    pub fn from_snapshot(snapshot: &'a Snapshot) -> Self {
        Self::new(
            snapshot.has_data,
            snapshot.coherent,
            snapshot.generation_stale,
            snapshot.meta.as_ref(),
        )
    }

    pub fn stat(&self, backend: &str) -> Option<&'a BackendStat> {
        self.meta?
            .backends
            .iter()
            .find(|stat| stat.backend == backend)
    }

    /// Whether this backend was listed successfully in the snapshot.
    pub fn is_fresh(&self, backend: &BackendId) -> bool {
        self.stat(backend.as_str())
            .is_some_and(BackendStat::is_fresh)
    }

    /// Whether this backend's metadata is known not to be current.
    pub fn metadata_is_stale(&self, backend: &BackendId) -> bool {
        self.stat(backend.as_str())
            .is_some_and(BackendStat::metadata_is_stale)
    }

    /// Backends with a successful statistic, as their canonical names.
    pub fn fresh_set(&self) -> HashSet<&'a str> {
        self.meta
            .map(|meta| {
                meta.backends
                    .iter()
                    .filter(|stat| stat.is_fresh())
                    .map(|stat| stat.backend.as_str())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Backends without a successful statistic in this snapshot.
    pub fn missing(&self, backends: &[BackendId]) -> Vec<BackendId> {
        backends
            .iter()
            .filter(|id| !self.is_fresh(id))
            .cloned()
            .collect()
    }

    /// Whether every backend has a fresh statistic. An empty set never counts
    /// as fully covered.
    pub fn all_fresh(&self, backends: &[BackendId]) -> bool {
        !backends.is_empty() && backends.iter().all(|id| self.is_fresh(id))
    }

    /// Whether any backend's metadata refresh was skipped or fell back.
    pub fn any_metadata_stale(&self, backends: &[BackendId]) -> bool {
        backends.iter().any(|id| self.metadata_is_stale(id))
    }

    /// Whether at least one backend produced a fresh statistic.
    pub fn any_backend_succeeded(&self, backends: &[BackendId]) -> bool {
        backends.iter().any(|id| self.is_fresh(id))
    }

    /// The view-aware stale rule used by the manager.
    ///
    /// An absent cache is not stale (callers check `has_data` separately). A
    /// generation mismatch or incoherent snapshot is always stale, and a
    /// backend without a fresh statistic makes the view stale.
    pub fn is_stale_for(&self, backends: &[BackendId]) -> bool {
        if !self.has_data {
            return false;
        }
        if !self.coherent || self.generation_stale {
            return true;
        }
        let Some(meta) = self.meta else {
            return true;
        };
        let present: HashSet<&str> = meta
            .backends
            .iter()
            .filter(|stat| stat.is_fresh())
            .map(|stat| stat.backend.as_str())
            .collect();
        backends.iter().any(|id| !present.contains(id.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::CACHE_VERSION;

    fn stat(backend: &str, fresh: bool, metadata_stale: bool) -> BackendStat {
        BackendStat {
            backend: backend.to_string(),
            count: 1,
            duration_ms: 1,
            error: (!fresh).then(|| "failed".to_string()),
            note: metadata_stale.then(|| "metadata not refreshed (needs sudo or failed)".into()),
            preserved: !fresh,
            metadata_stale,
        }
    }

    fn meta(stats: Vec<BackendStat>) -> CacheMeta {
        CacheMeta {
            version: CACHE_VERSION,
            mode: "available".into(),
            updated_at: 0,
            count: stats.iter().map(|stat| stat.count).sum(),
            generation: "g".into(),
            backends: stats,
            shards: Vec::new(),
            index_hash: 0,
            records_hash: 0,
        }
    }

    #[test]
    fn coverage_requires_every_enabled_backend() {
        let meta = meta(vec![stat("pacman", true, false)]);
        let health = CacheHealth::from_meta(&meta);
        assert!(health.all_fresh(&[BackendId::Pacman]));
        assert!(!health.all_fresh(&[BackendId::Pacman, BackendId::Apt]));
        assert!(!health.all_fresh(&[]), "empty coverage is never fresh");
        assert_eq!(
            health.missing(&[BackendId::Pacman, BackendId::Apt]),
            vec![BackendId::Apt]
        );
    }

    #[test]
    fn stale_rule_handles_missing_incoherent_and_generation_mismatch() {
        let meta = meta(vec![stat("pacman", true, false)]);
        assert!(
            !CacheHealth::new(false, true, false, Some(&meta)).is_stale_for(&[BackendId::Pacman])
        );
        assert!(
            CacheHealth::new(true, false, false, Some(&meta)).is_stale_for(&[BackendId::Pacman])
        );
        assert!(CacheHealth::new(true, true, true, Some(&meta)).is_stale_for(&[BackendId::Pacman]));
        assert!(CacheHealth::new(true, true, false, None).is_stale_for(&[BackendId::Pacman]));
        assert!(CacheHealth::new(true, true, false, Some(&meta)).is_stale_for(&[BackendId::Apt]));
        assert!(
            !CacheHealth::new(true, true, false, Some(&meta)).is_stale_for(&[BackendId::Pacman])
        );
    }

    #[test]
    fn builder_matches_refresh_and_picker_rules() {
        let root = build_stat(StatInput {
            backend: BackendId::Pacman,
            count: 2,
            duration_ms: 5,
            error: None,
            note: None,
            metadata_failed: false,
            needs_root_refresh: false,
            root_refreshed: true,
        });
        assert_eq!(root.note.as_deref(), Some("fresh via pacman -Sy (sudo)"));
        assert!(!root.metadata_stale);

        let skipped = build_stat(StatInput {
            backend: BackendId::Apt,
            count: 1,
            duration_ms: 5,
            error: None,
            note: Some("rootless".into()),
            metadata_failed: false,
            needs_root_refresh: true,
            root_refreshed: false,
        });
        assert!(skipped.metadata_stale);
        let note = skipped.note.unwrap();
        assert!(note.contains("rootless"));
        assert!(note.contains("needs sudo"));

        let failed = build_stat(StatInput {
            backend: BackendId::Dnf,
            count: 0,
            duration_ms: 5,
            error: Some("boom".into()),
            note: Some("x".into()),
            metadata_failed: true,
            needs_root_refresh: true,
            root_refreshed: false,
        });
        assert_eq!(
            failed.note.as_deref(),
            Some("x; metadata not refreshed (needs sudo or failed)"),
            "the metadata note must stay visible next to the listing error"
        );
        assert!(failed.metadata_stale);
    }

    #[test]
    fn metadata_staleness_includes_legacy_notes() {
        let meta = meta(vec![
            stat("pacman", true, false),
            BackendStat {
                backend: "apt".into(),
                count: 1,
                duration_ms: 1,
                error: None,
                note: Some("metadata not refreshed (needs sudo or failed)".into()),
                preserved: false,
                metadata_stale: false,
            },
        ]);
        let health = CacheHealth::from_meta(&meta);
        assert!(!health.metadata_is_stale(&BackendId::Pacman));
        assert!(health.metadata_is_stale(&BackendId::Apt));
        assert!(health.any_metadata_stale(&[BackendId::Pacman, BackendId::Apt]));
        assert!(health.any_backend_succeeded(&[BackendId::Pacman, BackendId::Apt]));
    }
}
