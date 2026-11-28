// SPDX-License-Identifier: GPL-2.0-only

use std::io::Write;

use serde::Deserialize;

use crate::backend::Config;
use crate::cache;
use crate::model::{BackendId, Package};
use crate::util::{format_timestamp, run_capture, truncate};

const WIDTH: usize = 78;

/// Render the fzf info card for `key` to stdout.
pub fn render(cfg: &Config, key: &str) -> Result<(), String> {
    if key == "__all__" {
        print_all_card();
        return Ok(());
    }
    let mode = std::env::var("FZPM_PICKER_MODE")
        .ok()
        .and_then(|value| crate::util::parse_mode_name(&value));
    let pkg = mode
        .and_then(|mode| cache::lookup_in_mode(mode, key))
        .or_else(|| cache::lookup(key));
    let Some(mut pkg) = pkg else {
        crate::outln!("Package details are not available yet.");
        crate::outln!("Key: {key}");
        return Ok(());
    };
    if pkg.backend == BackendId::Pacman {
        resolve_pacman(cfg, &mut pkg);
    } else if pkg.backend == BackendId::Flatpak && pkg.version.is_empty() {
        resolve_flatpak(cfg, &mut pkg);
    }
    print_base(&pkg);
    let _ = std::io::stdout().flush();

    match pkg.backend {
        BackendId::Pacman => enrich_pacman(cfg, &pkg),
        BackendId::Aur => enrich_aur(cfg, &pkg),
        BackendId::Flatpak => enrich_flatpak(cfg, &pkg),
        _ => {}
    }
    Ok(())
}

/// Resolve the exact package pacman would install for this name.
fn resolve_pacman(cfg: &Config, pkg: &mut Package) {
    let name = pkg.name.clone();
    let Ok(output) = run_capture(
        &cfg.pacman_cmd,
        &[
            "-Sp".to_string(),
            "--print-format".to_string(),
            "%r\t%n\t%v".to_string(),
            name.clone(),
        ],
    ) else {
        return;
    };
    if !output.status.success() {
        return;
    }
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() >= 3 && fields[1] == name {
            pkg.repo = fields[0].to_string();
            pkg.version = fields[2].to_string();
            break;
        }
    }
}

/// Show pacman's own stanza for the resolved package.
fn enrich_pacman(cfg: &Config, pkg: &Package) {
    let name = pkg.name.clone();
    let Ok(output) = run_capture(&cfg.pacman_cmd, &["-Si".to_string(), name.clone()]) else {
        return;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || text.trim().is_empty() {
        return;
    }

    crate::outln!("{}", "─".repeat(WIDTH));
    if pkg.repo.is_empty() || pkg.version.is_empty() {
        crate::outln!(" pacman -Si {}", name);
    } else {
        crate::outln!(" pacman resolves to: {} {} {}", pkg.repo, name, pkg.version);
    }
    crate::outln!("{}", "─".repeat(WIDTH));

    if !pkg.repo.is_empty()
        && !pkg.version.is_empty()
        && let Some(stanza) = pacman_stanza(&text, &pkg.repo, &pkg.version)
    {
        crate::util::safe_print(&stanza);
    } else {
        crate::util::safe_print(&text);
    }
}

fn pacman_stanza(text: &str, repo: &str, version: &str) -> Option<String> {
    let mut stanzas: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            if !current.trim().is_empty() {
                stanzas.push(std::mem::take(&mut current));
            }
        } else {
            current.push_str(line);
            current.push('\n');
        }
    }
    if !current.trim().is_empty() {
        stanzas.push(current);
    }
    stanzas.into_iter().find(|stanza| {
        let mut found_repo = None;
        let mut found_version = None;
        for line in stanza.lines() {
            if let Some((key, value)) = line.split_once(':') {
                match key.trim() {
                    "Repository" => found_repo = Some(value.trim()),
                    "Version" => found_version = Some(value.trim()),
                    _ => {}
                }
            }
        }
        found_repo == Some(repo) && found_version == Some(version)
    })
}

fn print_all_card() {
    crate::outln!("{}", "═".repeat(WIDTH));
    crate::outln!(" ALL — update everything");
    crate::outln!("{}", "═".repeat(WIDTH));
    crate::outln!();
    crate::outln!("Selects every package that currently has an update available.");
    crate::outln!("Each backend is asked to upgrade without further prompts:");
    crate::outln!();
    crate::outln!("  pacman   -Syu --noconfirm");
    crate::outln!("  paru/yay -Syu --noconfirm   (repos + AUR)");
    crate::outln!("  flatpak  update -y --noninteractive");
    crate::outln!();
    crate::outln!("The package list on the left is updated live while caches refresh.");
}

fn print_base(pkg: &Package) {
    crate::outln!("{}", "═".repeat(WIDTH));
    crate::outln!(" {}  {}", pkg.name, pkg.version);
    crate::outln!("{}", "═".repeat(WIDTH));
    field("Name", &pkg.name);
    field(
        "Version",
        if pkg.version.is_empty() {
            "unknown"
        } else {
            &pkg.version
        },
    );
    field("Backend", pkg.backend.label());
    if !pkg.repo.is_empty() {
        field("Repository", &pkg.repo);
    }
    if !pkg.scope.is_empty() {
        field("Scope", &pkg.scope);
    }
    let status = match &pkg.status {
        crate::model::Status::Available => "available".to_string(),
        crate::model::Status::Installed => {
            let installed = pkg.installed_version.as_deref().unwrap_or(&pkg.version);
            format!("installed ({installed})")
        }
        crate::model::Status::Upgrade { from } => {
            format!("update available: {from} → {}", pkg.version)
        }
        crate::model::Status::Marker => "all packages".to_string(),
    };
    field("Status", &status);
    if !pkg.description.is_empty() {
        field("Description", &pkg.description);
    }
    if !pkg.url.is_empty() {
        field("URL", &pkg.url);
    }
    let size = pkg.size_summary();
    if size != "-" {
        field("Size", &size);
    }
    if !pkg.arch.is_empty() {
        field("Architecture", &pkg.arch);
    }
    if !pkg.license.is_empty() {
        field("License", truncate(&pkg.license, 200).as_str());
    }
    if !pkg.packager.is_empty() {
        field("Packager", &pkg.packager);
    }
    if pkg.build_date > 0 {
        field("Build date", &format_timestamp(pkg.build_date));
    }
    if !pkg.deps.is_empty() {
        field("Depends on", &pkg.deps.join(" "));
    }
    if !pkg.provides.is_empty() {
        field("Provides", &pkg.provides.join(" "));
    }
    for (key, value) in &pkg.extra {
        field(key, value);
    }
    crate::outln!();
}

fn field(label: &str, value: &str) {
    let indent = 14;
    let mut first = true;
    let mut line = String::new();
    let flush = |line: &mut String, first: &mut bool| {
        if *first {
            crate::outln!("{:width$} {}", format!("{label}:"), line, width = indent);
            *first = false;
        } else {
            crate::outln!("{:width$} {}", "", line, width = indent);
        }
        line.clear();
    };
    for word in value.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > WIDTH - indent - 1
        {
            flush(&mut line, &mut first);
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        flush(&mut line, &mut first);
    } else if first {
        crate::outln!("{label}:");
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct AurResponse {
    results: Vec<AurInfo>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct AurInfo {
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "Version")]
    version: Option<String>,
    #[serde(rename = "Description")]
    description: Option<String>,
    #[serde(rename = "URL")]
    url: Option<String>,
    #[serde(rename = "NumVotes")]
    votes: Option<i64>,
    #[serde(rename = "Popularity")]
    popularity: Option<f64>,
    #[serde(rename = "OutOfDate")]
    out_of_date: Option<i64>,
    #[serde(rename = "Maintainer")]
    maintainer: Option<String>,
    #[serde(rename = "LastModified")]
    last_modified: Option<i64>,
    #[serde(rename = "Submitted")]
    submitted: Option<i64>,
    #[serde(rename = "PackageBase")]
    package_base: Option<String>,
    #[serde(rename = "Depends")]
    depends: Vec<String>,
    #[serde(rename = "MakeDepends")]
    make_depends: Vec<String>,
    #[serde(rename = "OptDepends")]
    opt_depends: Vec<String>,
    #[serde(rename = "Provides")]
    provides: Vec<String>,
    #[serde(rename = "Conflicts")]
    conflicts: Vec<String>,
    #[serde(rename = "Replaces")]
    replaces: Vec<String>,
    #[serde(rename = "Keywords")]
    keywords: Vec<String>,
}

fn enrich_aur(cfg: &Config, pkg: &Package) {
    let name = pkg.name.clone();
    let cache_file = cache::aur_info_dir().join(format!("{}.json", safe_name(&name)));
    let json = match std::fs::read_to_string(&cache_file) {
        Ok(text) => Some(text),
        Err(_) => {
            if cfg.no_network {
                None
            } else {
                crate::outln!("Fetching AUR metadata…");
                let _ = std::io::stdout().flush();
                let url = format!(
                    "https://aur.archlinux.org/rpc/v5/info?arg[]={}",
                    url_encode(&name)
                );
                let output = run_capture(
                    "curl",
                    &[
                        "-sS".into(),
                        "--max-time".into(),
                        "3".into(),
                        "--fail".into(),
                        url,
                    ],
                );
                match output {
                    Ok(output) if output.status.success() => {
                        let text = String::from_utf8_lossy(&output.stdout).into_owned();
                        if let Ok(response) = serde_json::from_str::<AurResponse>(&text) {
                            if !response.results.is_empty() {
                                let _ = std::fs::create_dir_all(cache::aur_info_dir());
                                let tmp = cache_file.with_extension("tmp");
                                if std::fs::write(&tmp, &text).is_ok() {
                                    let _ = std::fs::rename(&tmp, &cache_file);
                                }
                                Some(text)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            }
        }
    };

    let Some(json) = json else {
        crate::outln!("AUR metadata is not available (offline or not cached).");
        crate::outln!("AUR URL     : https://aur.archlinux.org/packages/{}", name);
        return;
    };
    let Ok(response) = serde_json::from_str::<AurResponse>(&json) else {
        crate::outln!("Could not parse cached AUR metadata.");
        return;
    };
    let Some(info) = response.results.first() else {
        crate::outln!("This package was not found in the AUR.");
        return;
    };

    crate::outln!("{}", "─".repeat(WIDTH));
    crate::outln!(" AUR metadata");
    crate::outln!("{}", "─".repeat(WIDTH));
    if let Some(version) = &info.version {
        field("AUR version", version);
    }
    if let Some(description) = &info.description
        && !description.trim().is_empty()
    {
        field("AUR summary", description);
    }
    if let Some(url) = &info.url
        && !url.trim().is_empty()
    {
        field("Upstream URL", url);
    }
    field(
        "AUR URL",
        &format!("https://aur.archlinux.org/packages/{}", name),
    );
    if let Some(base) = &info.package_base
        && base != &name
    {
        field("Package base", base);
    }
    if let Some(votes) = info.votes {
        field("Votes", &votes.to_string());
    }
    if let Some(popularity) = info.popularity {
        field("Popularity", &format!("{popularity:.2}"));
    }
    match info.maintainer.as_deref() {
        Some(maintainer) if !maintainer.is_empty() => field("Maintainer", maintainer),
        _ => field("Maintainer", "(orphaned)"),
    }
    match info.out_of_date {
        Some(ts) if ts > 0 => field("Out of date", &format_timestamp(ts)),
        _ => field("Out of date", "no"),
    }
    if let Some(ts) = info.last_modified
        && ts > 0
    {
        field("Last modified", &format_timestamp(ts));
    }
    if let Some(ts) = info.submitted
        && ts > 0
    {
        field("Submitted", &format_timestamp(ts));
    }
    list_field("AUR deps", &info.depends);
    list_field("Make deps", &info.make_depends);
    list_field("Opt deps", &info.opt_depends);
    list_field("Provides", &info.provides);
    list_field("Conflicts", &info.conflicts);
    list_field("Replaces", &info.replaces);
    list_field("Keywords", &info.keywords);
}

/// Resolve the version/remote Flatpak reports for this app ID.
fn resolve_flatpak(cfg: &Config, pkg: &mut Package) {
    let app = pkg.name.clone();
    let args = vec![
        "search".to_string(),
        "--columns=application,name,version,branch,remotes".to_string(),
        app.clone(),
    ];
    let Ok(output) = run_capture(&cfg.flatpak_cmd, &args) else {
        return;
    };
    if !output.status.success() {
        return;
    }
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() >= 5 && fields[0] == app {
            pkg.version = fields[2].to_string();
            pkg.repo = fields[4].to_string();
            break;
        }
    }
}

fn enrich_flatpak(cfg: &Config, pkg: &Package) {
    let app = pkg.name.clone();
    let args = vec![
        "search".to_string(),
        "--columns=application,name,version,branch,remotes".to_string(),
        app.clone(),
    ];
    let Ok(output) = run_capture(&cfg.flatpak_cmd, &args) else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let rows: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.split('\t').next() == Some(app.as_str()))
        .map(str::to_string)
        .collect();
    if rows.is_empty() {
        return;
    }
    crate::outln!("{}", "─".repeat(WIDTH));
    crate::outln!(" flatpak search {}", app);
    crate::outln!("{}", "─".repeat(WIDTH));
    for row in rows {
        crate::outln!("{}", row);
    }
}

fn list_field(label: &str, values: &[String]) {
    if !values.is_empty() {
        field(label, &truncate(&values.join(" "), 400));
    }
}

fn safe_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn url_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}
