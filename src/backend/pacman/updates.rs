// SPDX-License-Identifier: GPL-2.0-only

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateEntry {
    pub name: String,
    pub from: String,
    pub to: String,
}

/// Parse the update lines printed by pacman. Lines containing `[` are
/// IgnorePkg markers and are skipped, matching `checkupdates`.
pub fn parse_updates(text: &str) -> Vec<UpdateEntry> {
    let mut updates = Vec::new();
    for line in text.lines() {
        if line.contains('[') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 4 || fields[2] != "->" {
            continue;
        }
        updates.push(UpdateEntry {
            name: fields[0].to_string(),
            from: fields[1].to_string(),
            to: fields[3].to_string(),
        });
    }
    updates
}

/// Parse the `Key : Value` stanzas printed by `pacman -Si`.
///
/// Returns `(name, repository, version)` for every complete stanza. When a
/// name occurs in more than one repository, callers keep the first stanza,
/// matching pacman's repository priority.
pub fn parse_info_stanzas(output: &str) -> Vec<(String, String, String)> {
    let mut resolved = Vec::new();
    let mut name = None;
    let mut repo = None;
    let mut version = None;
    for line in output.lines() {
        if line.trim().is_empty() {
            if let Some(name) = name.take() {
                resolved.push((
                    name,
                    repo.take().unwrap_or_default(),
                    version.take().unwrap_or_default(),
                ));
            }
            repo = None;
            version = None;
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim() {
            "Name" => name = Some(value.trim().to_string()),
            "Repository" => repo = Some(value.trim().to_string()),
            "Version" => version = Some(value.trim().to_string()),
            _ => {}
        }
    }
    if let Some(name) = name {
        resolved.push((name, repo.unwrap_or_default(), version.unwrap_or_default()));
    }
    resolved
}
