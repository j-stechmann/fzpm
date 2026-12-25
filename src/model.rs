// SPDX-License-Identifier: GPL-2.0-only

//! Package identity, constructors and metadata accessors.

use std::hash::{Hash, Hasher};

mod backend;
mod format;

pub use backend::{
    BackendId, BackendStat, EXTRA_APP_ID, EXTRA_BRANCH, EXTRA_INSTALLATION, LIST_SEP, Status,
};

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
    fn summary_line_is_compact_and_single_line() {
        let pkg = sample();
        assert_eq!(pkg.summary_line(), "  neovim  0.12.5-1 → 0.12.6-1  [extra]");
        assert_eq!(pkg.summary_line().lines().count(), 1);

        let mut unsafe_pkg = sample();
        unsafe_pkg.name = "neo\nvim\t".into();
        unsafe_pkg.repo = "ex\ttra".into();
        unsafe_pkg.version = "0.12.6\n-1".into();
        let line = unsafe_pkg.summary_line();
        assert_eq!(line, "  neo vim  0.12.5-1 → 0.12.6 -1  [ex tra]");
        assert_eq!(line.lines().count(), 1);
        assert!(!line.chars().any(char::is_control));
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
    fn unknown_backend_names_are_rejected() {
        assert_eq!(BackendId::parse("pacman"), Some(BackendId::Pacman));
        assert_eq!(BackendId::parse("arch"), Some(BackendId::Pacman));
        assert_eq!(BackendId::parse("debian"), Some(BackendId::Apt));
        assert_eq!(BackendId::parse("nix"), None);
        assert_eq!(BackendId::parse(""), None);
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
