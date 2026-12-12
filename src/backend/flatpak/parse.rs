// SPDX-License-Identifier: GPL-2.0-only

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    pub application: String,
    pub name: String,
    pub version: String,
    pub origin: String,
    pub installation: String,
    pub branch: String,
    pub arch: String,
}

impl InstalledApp {
    pub(super) fn version_or_branch(&self) -> String {
        if self.version.is_empty() {
            self.branch.clone()
        } else {
            self.version.clone()
        }
    }

    pub(super) fn description(&self) -> String {
        if self.name.is_empty() {
            format!("Flatpak application ({})", self.branch)
        } else {
            format!("{} · {}", self.name, self.branch)
        }
    }

    pub(super) fn cache_key(&self) -> String {
        crate::key::make_flatpak(
            &self.origin,
            &self.installation,
            &self.application,
            &self.branch,
            &self.arch,
        )
    }
}

pub(super) const INSTALLED_COLUMNS: &str =
    "application,name,version,origin,installation,branch,arch";
pub(super) const AVAILABLE_COLUMNS: &str = "application,name,version,origin,branch,arch";

/// Whether the first line is a header whose field order differs from the one we
/// requested. A compatibility implementation that ignores `--columns` would
/// otherwise shift every value into the wrong field.
fn normalize_header_field(field: &str) -> String {
    let field = field.trim().to_ascii_lowercase();
    if field == "application id" {
        "application".to_string()
    } else {
        field
    }
}

pub(super) fn unexpected_header(output: &str, expected: &str) -> bool {
    let Some(line) = output.lines().find(|line| !line.trim().is_empty()) else {
        return false;
    };
    let lower: Vec<String> = line.split('\t').map(normalize_header_field).collect();
    let known = [
        "application",
        "application id",
        "name",
        "version",
        "origin",
        "installation",
        "branch",
        "arch",
    ];
    if lower
        .iter()
        .filter(|field| known.contains(&field.as_str()))
        .count()
        < 2
    {
        return false;
    }
    lower.join(",") != expected
}

fn expected_header(fields: &[&str], expected: &str) -> bool {
    fields
        .iter()
        .map(|field| normalize_header_field(field))
        .collect::<Vec<_>>()
        .join(",")
        == expected
}

/// Number of non-empty lines that are data rather than the expected header.
pub(super) fn data_line_count(output: &str, expected: &str) -> usize {
    output
        .lines()
        .filter(|line| {
            if line.trim().is_empty() {
                return false;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            !expected_header(&fields, expected)
        })
        .count()
}

/// Parse `flatpak list --app --columns=...` output.
pub fn parse_installed_apps(output: &str) -> Vec<InstalledApp> {
    let mut apps = Vec::new();
    for line in output.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 7 || f[0].is_empty() || expected_header(&f, INSTALLED_COLUMNS) {
            continue;
        }
        apps.push(InstalledApp {
            application: f[0].to_string(),
            name: f[1].to_string(),
            version: f[2].to_string(),
            origin: f[3].to_string(),
            installation: f[4].to_string(),
            branch: f[5].to_string(),
            arch: f[6].to_string(),
        });
    }
    apps
}

pub fn parse_installed_apps_json(output: &str) -> std::result::Result<Vec<InstalledApp>, String> {
    let value: serde_json::Value = serde_json::from_str(output)
        .map_err(|err| format!("flatpak list --json returned invalid JSON: {err}"))?;
    let rows = value
        .as_array()
        .ok_or_else(|| "flatpak list --json did not return an array".to_string())?;
    let field = |row: &serde_json::Value, names: &[&str]| {
        names
            .iter()
            .find_map(|name| row.get(*name).and_then(serde_json::Value::as_str))
            .unwrap_or("")
            .to_string()
    };
    let mut apps = Vec::new();
    for row in rows {
        let application = field(row, &["application", "application_id"]);
        if !plausible_application(&application) {
            return Err(
                "flatpak list --json did not identify a plausible application id; cannot read installed applications"
                    .to_string(),
            );
        }
        let installation = field(row, &["installation", "installation_id"]);
        let branch = field(row, &["branch"]);
        let arch = field(row, &["arch"]);
        if installation.is_empty() || branch.is_empty() || !plausible_arch(&arch) {
            return Err(
                "flatpak list --json did not identify the installed ref (installation/branch/arch); cannot read installed applications"
                    .to_string(),
            );
        }
        apps.push(InstalledApp {
            application,
            name: field(row, &["name"]),
            version: field(row, &["version"]),
            origin: field(row, &["origin"]),
            installation,
            branch,
            arch,
        });
    }
    Ok(apps)
}

/// Unique scopes from a clean single-column `flatpak list` response.
pub(super) fn single_column_scopes(output: &str) -> Vec<String> {
    let mut scopes = Vec::new();
    for line in output.lines() {
        let scope = line.trim();
        // A single-column response contains installation names only. Flatpak
        // prints a non-default system installation as `system (<id>)`; that
        // display string is valid here even though it contains a space. Any
        // other whitespace-separated line is a full compatibility row, so let
        // the JSON fallback identify the scope by field name instead.
        let single_column = !scope.chars().any(char::is_whitespace) || is_system_display(scope);
        if !scope.is_empty()
            && single_column
            && !scope.eq_ignore_ascii_case("installation")
            && !scopes.iter().any(|known| known == scope)
        {
            scopes.push(scope.to_string());
        }
    }
    scopes
}

/// Whether every non-empty line is either a header or one recognizable
/// single-column installation name. A line such as `named install` means the
/// response is a different layout, so returning the scopes parsed so far would
/// silently drop a named installation.
pub(super) fn single_column_output_is_clean(output: &str) -> bool {
    output.lines().all(|line| {
        let line = line.trim();
        line.is_empty()
            || line.eq_ignore_ascii_case("installation")
            || !line.chars().any(char::is_whitespace)
            || is_system_display(line)
    })
}

pub(super) fn plausible_application(value: &str) -> bool {
    value.contains('.') && !value.chars().any(char::is_whitespace)
}

/// Whether `scope` is Flatpak's display name for a non-default system
/// installation (`system (<id>)`).
fn is_system_display(scope: &str) -> bool {
    scope
        .strip_prefix("system (")
        .and_then(|rest| rest.strip_suffix(')'))
        .is_some_and(|id| !id.trim().is_empty())
}

/// The installation identifier accepted by `flatpak --installation=NAME`.
pub(super) fn installation_id(scope: &str) -> &str {
    scope
        .strip_prefix("system (")
        .and_then(|rest| rest.strip_suffix(')'))
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or(scope)
}

/// Installation scopes from `flatpak list --json`.
///
/// `None` means the JSON rows exist but do not name an installation, as with a
/// scoped `flatpak list --user`. Callers then check the explicit scopes rather
/// than guessing from a text column.
pub fn installation_scopes_from_json(
    output: &str,
) -> std::result::Result<Option<Vec<String>>, String> {
    let value: serde_json::Value = serde_json::from_str(output)
        .map_err(|err| format!("flatpak list --json returned invalid JSON: {err}"))?;
    let rows = value
        .as_array()
        .ok_or_else(|| "flatpak list --json did not return an array".to_string())?;
    if rows.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let mut scopes = Vec::new();
    let mut missing = false;
    for row in rows {
        match row
            .get("installation")
            .or_else(|| row.get("installation_id"))
            .and_then(serde_json::Value::as_str)
        {
            Some(scope) if !scope.trim().is_empty() => {
                let scope = scope.trim();
                if !scopes.iter().any(|known| known == scope) {
                    scopes.push(scope.to_string());
                }
            }
            _ => missing = true,
        }
    }
    if missing { Ok(None) } else { Ok(Some(scopes)) }
}

/// Parse `flatpak remote-ls --app --columns=...` output.
pub fn parse_available_refs(output: &str) -> Vec<AvailableRef> {
    let mut refs = Vec::new();
    for line in output.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 6 || f[0].is_empty() || expected_header(&f, AVAILABLE_COLUMNS) {
            continue;
        }
        refs.push(AvailableRef {
            application: f[0].to_string(),
            name: f[1].to_string(),
            version: f[2].to_string(),
            origin: f[3].to_string(),
            branch: f[4].to_string(),
            arch: f[5].to_string(),
        });
    }
    refs
}

pub(super) fn looks_like_ref(reference: &AvailableRef) -> bool {
    plausible_application(&reference.application)
        && !reference.origin.is_empty()
        && !reference.branch.is_empty()
        && plausible_arch(&reference.arch)
}

/// Flatpak ships on many architectures and new ones appear over time, so
/// validate the shape (no whitespace/header, usually containing a digit)
/// rather than a fixed allowlist. The default text layout puts the origin in
/// the architecture position, and origins like `flathub` fail this check.
pub(super) fn plausible_arch(arch: &str) -> bool {
    !arch.is_empty()
        && (arch == "arm" || arch.chars().any(|ch| ch.is_ascii_digit()))
        && !arch.chars().any(char::is_whitespace)
        && !matches!(
            arch.to_ascii_lowercase().as_str(),
            "application"
                | "application id"
                | "name"
                | "version"
                | "origin"
                | "installation"
                | "branch"
                | "arch"
        )
}

pub fn parse_available_refs_json(output: &str) -> std::result::Result<Vec<AvailableRef>, String> {
    let value: serde_json::Value = serde_json::from_str(output)
        .map_err(|err| format!("flatpak remote-ls --json returned invalid JSON: {err}"))?;
    let rows = value
        .as_array()
        .ok_or_else(|| "flatpak remote-ls --json did not return an array".to_string())?;
    let field = |row: &serde_json::Value, names: &[&str]| {
        names
            .iter()
            .find_map(|name| row.get(*name).and_then(serde_json::Value::as_str))
            .unwrap_or("")
            .to_string()
    };
    let mut refs = Vec::new();
    for row in rows {
        let application = field(row, &["application", "application_id"]);
        let origin = field(row, &["origin"]);
        let branch = field(row, &["branch"]);
        let arch = field(row, &["arch"]);
        if !plausible_application(&application)
            || origin.is_empty()
            || branch.is_empty()
            || !plausible_arch(&arch)
        {
            return Err(
                "flatpak remote-ls --json did not identify a plausible ref (application/origin/branch/arch); cannot read available applications"
                    .to_string(),
            );
        }
        refs.push(AvailableRef {
            application,
            name: field(row, &["name"]),
            version: field(row, &["version"]),
            origin,
            branch,
            arch,
        });
    }
    Ok(refs)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableRef {
    pub application: String,
    pub name: String,
    pub version: String,
    pub origin: String,
    pub branch: String,
    pub arch: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_column_scopes_ignore_headers_and_duplicates() {
        assert_eq!(
            single_column_scopes("installation\nsystem\nuser\nuser\n"),
            vec!["system".to_string(), "user".to_string()]
        );
        assert!(single_column_scopes("system\torg.example.App\n").is_empty());
        assert!(
            single_column_scopes("System org.example.App 1.0 stable flathub system\n").is_empty()
        );
        assert_eq!(
            single_column_scopes("custom-installation\n"),
            vec!["custom-installation".to_string()]
        );
        assert_eq!(
            single_column_scopes("system\nsystem (custom)\n"),
            vec!["system".to_string(), "system (custom)".to_string()]
        );
        assert_eq!(installation_id("system (custom)"), "custom");
        assert_eq!(installation_id("system"), "system");
        assert_eq!(installation_id("custom"), "custom");
    }

    #[test]
    fn json_scopes_follow_field_names_not_column_positions() {
        let both = r#"[
            {"name":"Example","application_id":"org.example.App","branch":"stable","arch":"x86_64","origin":"flathub","installation":"system"},
            {"name":"Platform","application_id":"org.freedesktop.Platform","branch":"stable","arch":"x86_64","origin":"flathub","installation":"user"}
        ]"#;
        assert_eq!(
            installation_scopes_from_json(both).unwrap(),
            Some(vec!["system".to_string(), "user".to_string()])
        );

        // A scoped listing omits the installation field entirely.
        let scoped =
            r#"[{"name":"Mesa","application_id":"org.freedesktop.Platform","branch":"25.08"}]"#;
        assert_eq!(installation_scopes_from_json(scoped).unwrap(), None);
        assert_eq!(
            installation_scopes_from_json("[]").unwrap(),
            Some(Vec::new())
        );
    }

    #[test]
    fn partial_single_column_scope_output_is_not_accepted() {
        assert!(single_column_output_is_clean(
            "installation\nsystem\nsystem (custom)\n"
        ));
        assert!(!single_column_output_is_clean("system\nnamed install\n"));
    }

    #[test]
    fn text_headers_are_skipped_and_reordered_headers_are_detected() {
        let expected = "Application\tName\tVersion\tOrigin\tInstallation\tBranch\tArch\norg.example.App\tExample\t1.0\tflathub\tsystem\tstable\tx86_64\n";
        let apps = parse_installed_apps(expected);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].application, "org.example.App");

        let reordered = "Name\tApplication ID\tVersion\tBranch\tArch\tOrigin\tInstallation\n";
        assert!(unexpected_header(reordered, INSTALLED_COLUMNS));
        assert!(!unexpected_header(expected, INSTALLED_COLUMNS));
        let origin_named_app = "org.example.App\tOrigin\t1.0\tflathub\tsystem\tstable\tx86_64\n";
        assert!(!unexpected_header(origin_named_app, INSTALLED_COLUMNS));
        let canonical = "Application ID\tName\tVersion\tOrigin\tInstallation\tBranch\tArch\n";
        assert!(!unexpected_header(canonical, INSTALLED_COLUMNS));
        assert_eq!(data_line_count(canonical, INSTALLED_COLUMNS), 0);

        let json = r#"[{"application_id":"org.example.App","name":"Example","version":"1.0","origin":"flathub","installation":"user","branch":"stable","arch":"x86_64"}]"#;
        let apps = parse_installed_apps_json(json).unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].installation, "user");
    }

    #[test]
    fn available_json_uses_field_names() {
        let json = r#"[{"application_id":"org.example.App","name":"Example","version":"1.0","origin":"flathub","branch":"stable","arch":"x86_64"}]"#;
        let refs = parse_available_refs_json(json).unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].application, "org.example.App");
        assert_eq!(refs[0].origin, "flathub");
    }

    #[test]
    fn json_rejects_implausible_application_ids() {
        let installed = r#"[{"application_id":"--all","installation":"user","branch":"stable","arch":"x86_64"}]"#;
        assert!(parse_installed_apps_json(installed).is_err());
        let available =
            r#"[{"application_id":"--all","origin":"flathub","branch":"stable","arch":"x86_64"}]"#;
        assert!(parse_available_refs_json(available).is_err());
    }

    #[test]
    fn unknown_json_schemas_are_not_an_empty_list() {
        let unknown = r#"[{"name":"Example","branch":"stable"}]"#;
        assert!(parse_installed_apps_json(unknown).is_err());
        assert!(parse_available_refs_json(unknown).is_err());
        assert!(parse_installed_apps_json("[]").unwrap().is_empty());
        assert!(parse_available_refs_json("[]").unwrap().is_empty());
    }

    #[test]
    fn header_only_text_is_an_empty_list() {
        assert_eq!(
            data_line_count(
                "Application\tName\tVersion\tOrigin\tInstallation\tBranch\tArch\n",
                INSTALLED_COLUMNS
            ),
            0
        );
        assert_eq!(
            data_line_count(
                "Application\tName\tVersion\tOrigin\tBranch\tArch\n",
                AVAILABLE_COLUMNS
            ),
            0
        );
        assert_eq!(
            data_line_count(
                "org.example.App\tExample\t1.0\tflathub\tuser\tstable\tx86_64\n",
                INSTALLED_COLUMNS
            ),
            1
        );
    }

    #[test]
    fn architecture_validation_is_shape_based() {
        assert!(plausible_arch("x86_64"));
        assert!(plausible_arch("ppc64el"));
        assert!(plausible_arch("s390x"));
        assert!(plausible_arch("loong64"));
        assert!(plausible_arch("arm"));
        assert!(!plausible_arch("flathub"));
        assert!(!plausible_arch("stable"));
    }

    #[test]
    fn json_scopes_reject_malformed_output() {
        assert!(installation_scopes_from_json("not json").is_err());
        assert!(installation_scopes_from_json("{}").is_err());
    }
}
