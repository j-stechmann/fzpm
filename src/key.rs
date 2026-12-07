// SPDX-License-Identifier: GPL-2.0-only

//! Package cache-key syntax.
//!
//! Most keys are `backend:repo:scope:name`. Flatpak installed and update keys
//! append the branch and architecture:
//! `flatpak:origin:installation:application:branch:arch`.
//!
//! Keeping the syntax here means callers never need to split a key by hand or
//! guess how many fields a Flatpak ref has.

use crate::model::BackendId;

/// Build the generic `backend:repo:scope:name` key.
pub fn make(backend: &BackendId, repo: &str, scope: &str, name: &str) -> String {
    format!("{}:{}:{}:{}", backend.as_str(), repo, scope, name)
}

/// Build the longer Flatpak installed/update key.
pub fn make_flatpak(
    origin: &str,
    installation: &str,
    application: &str,
    branch: &str,
    arch: &str,
) -> String {
    format!("flatpak:{origin}:{installation}:{application}:{branch}:{arch}")
}

/// The backend named by a key's prefix.
pub fn backend(key: &str) -> Option<BackendId> {
    let (prefix, _) = key.split_once(':')?;
    BackendId::parse(prefix)
}

/// Whether this is a Flatpak key (available or installed shape).
pub fn is_flatpak(key: &str) -> bool {
    key.starts_with("flatpak:")
}

/// The package name embedded in a key.
///
/// Generic keys carry it in the fourth field. Flatpak available keys also use
/// the fourth field, while installed/update keys end in
/// `application:branch:arch`; reading from the right keeps a colon in the
/// installation id harmless.
pub fn package_name(key: &str) -> Option<&str> {
    if is_flatpak(key) {
        let fields: Vec<&str> = key.split(':').collect();
        if fields.len() >= 6 {
            return fields.get(fields.len() - 3).copied();
        }
        return fields.get(3).copied();
    }
    key.splitn(4, ':').nth(3)
}

/// The `(application, branch, arch)` suffix of an installed/update Flatpak key.
///
/// Available Flatpak keys (`flatpak:::application`) return `None`.
pub fn flatpak_parts(key: &str) -> Option<(&str, &str, &str)> {
    if !is_flatpak(key) {
        return None;
    }
    let fields: Vec<&str> = key.split(':').collect();
    if fields.len() < 6 {
        return None;
    }
    Some((
        fields[fields.len() - 3],
        fields[fields.len() - 2],
        fields[fields.len() - 1],
    ))
}

/// Whether a key has the shape fzpm writes and a built-in backend prefix.
///
/// Used when recognizing a cache directory and when deciding whether a key is
/// evidence of ownership. Aliases are accepted, matching the previous
/// behavior of parsing the prefix through [`BackendId::parse`].
pub fn is_well_formed(key: &str) -> bool {
    key.matches(':').count() >= 3 && backend(key).is_some_and(|id| id.is_builtin())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_keys_roundtrip() {
        let key = make(&BackendId::Pacman, "extra", "", "neovim");
        assert_eq!(key, "pacman:extra::neovim");
        assert_eq!(backend(&key), Some(BackendId::Pacman));
        assert_eq!(package_name(&key), Some("neovim"));
        assert!(!is_flatpak(&key));
        assert!(is_well_formed(&key));
    }

    #[test]
    fn apt_arch_qualifiers_stay_in_the_name() {
        let key = make(&BackendId::Apt, "stable", "", "foo:amd64");
        assert_eq!(package_name(&key), Some("foo:amd64"));
    }

    #[test]
    fn flatpak_available_and_installed_shapes_are_understood() {
        let available = make(&BackendId::Flatpak, "", "", "org.example.App");
        assert_eq!(available, "flatpak:::org.example.App");
        assert_eq!(package_name(&available), Some("org.example.App"));
        assert_eq!(flatpak_parts(&available), None);

        let installed = make_flatpak(
            "flathub",
            "system (custom)",
            "org.example.App",
            "stable",
            "x86_64",
        );
        assert_eq!(
            package_name(&installed),
            Some("org.example.App"),
            "a colon in the installation id must not shift the name"
        );
        assert_eq!(
            flatpak_parts(&installed),
            Some(("org.example.App", "stable", "x86_64"))
        );
    }

    #[test]
    fn malformed_keys_are_not_well_formed() {
        assert!(!is_well_formed("__all__"));
        assert!(!is_well_formed("pacman:extra:neovim"));
        assert!(!is_well_formed("nix:stuff::pkg"));
        assert!(is_well_formed("pacman:::")); // prefix and shape only
    }
}
