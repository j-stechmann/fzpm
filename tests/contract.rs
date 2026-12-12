// SPDX-License-Identifier: GPL-2.0-only

//! Contract tests for the public CLI/JSON/cache surfaces.
//!
//! The scenario-heavy end-to-end tests live under `tests/e2e/`. This file
//! pins the shapes automation depends on: JSON action results, error objects,
//! cache summaries, record/index round-trips and the exit-code matrix. It
//! also pins the workflow rules that keep secrets narrow and third-party
//! actions pinned.

mod common;

use common::*;

#[test]
fn json_action_result_shape() {
    let env = TestEnv::new();
    env.pacman_script();

    let output = env.run(&["install", "-y", "--json", "neovim"]);
    assert_success(&output);
    let value: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("valid JSON");

    assert_eq!(value["command"], "install");
    assert_eq!(value["accepted"], true);
    assert_eq!(value["success"], true);
    assert_eq!(value["dry_run"], false);
    assert_eq!(value["all"], false);
    assert_eq!(value["exit_code"], 0);
    assert!(value["packages"].is_array());
    assert!(value["commands"].is_array());
    assert_eq!(value["packages"][0]["name"], "neovim");
    assert_eq!(value["packages"][0]["backend"], "pacman");
    assert!(
        value["commands"][0]["command"]
            .as_str()
            .unwrap_or_default()
            .contains("pacman")
    );
}

#[test]
fn json_error_and_usage_shape() {
    let env = TestEnv::new();
    env.pacman_script();

    let output = env.run(&["--json", "update", "--all", "foo"]);
    assert_eq!(output.status.code(), Some(2));
    let value: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("valid JSON");
    assert_eq!(value["success"], false);
    assert_eq!(value["exit_code"], 2);
    assert!(
        value["error"]
            .as_str()
            .unwrap_or_default()
            .contains("either package names or --all")
    );

    let output = env.run(&["--json", "--backend", "nope", "list"]);
    assert_eq!(output.status.code(), Some(2));
    let value: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("valid JSON");
    assert_eq!(value["success"], false);
    assert_eq!(value["exit_code"], 2);
    assert!(
        value["error"]
            .as_str()
            .unwrap_or_default()
            .contains("unknown backend")
    );
}

#[test]
fn cache_json_shapes() {
    let env = TestEnv::new();
    env.pacman_script();

    let refresh = env.run(&["cache", "refresh", "--mode", "available", "--json"]);
    assert_success(&refresh);
    let value: serde_json::Value = serde_json::from_str(&stdout(&refresh)).expect("valid JSON");
    for key in [
        "success",
        "modes",
        "total",
        "refreshed",
        "stale",
        "metadata_stale",
    ] {
        assert!(value.get(key).is_some(), "cache refresh is missing {key}");
    }
    assert_eq!(value["success"], true);

    let info = env.run(&["cache", "info", "--json"]);
    assert_success(&info);
    let infos: serde_json::Value = serde_json::from_str(&stdout(&info)).expect("valid JSON");
    let modes = infos.as_array().expect("cache info array");
    assert_eq!(modes.len(), 3);
    for mode in modes {
        for key in [
            "mode",
            "count",
            "updated_at",
            "stale",
            "metadata_stale",
            "coherent",
            "missing",
            "backends",
        ] {
            assert!(mode.get(key).is_some(), "cache info is missing {key}");
        }
    }
}

#[test]
fn record_and_index_lines_roundtrip() {
    use fzpm::model::{BackendId, Package, Status};

    let mut pkg = Package::new(BackendId::Pacman, "extra", "", "neovim", "0.12.6-1");
    pkg.status = Status::Upgrade {
        from: "0.12.5-1".into(),
    };
    pkg.installed_version = Some("0.12.5-1".into());
    pkg.description = "Fork of Vim".into();
    pkg.deps = vec!["glibc".into(), "libuv".into()];
    pkg.extra.push(("AUR URL".into(), "https://example".into()));

    let record = pkg.record_line();
    let parsed = Package::from_record(&record).expect("record round-trip");
    assert_eq!(parsed.key, pkg.key);
    assert_eq!(parsed.status, pkg.status);
    assert_eq!(parsed.deps, pkg.deps);
    assert_eq!(parsed.extra, pkg.extra);

    let index = pkg.index_line();
    let entry = fzpm::cache::parse_index_line(&index).expect("index line");
    assert_eq!(entry.name, "neovim");
    assert_eq!(entry.key, pkg.key);
    assert_eq!(entry.line, index);
}

#[test]
fn exit_code_contract() {
    let env = TestEnv::new();
    env.pacman_script();

    assert_eq!(env.run(&["--version"]).status.code(), Some(0));
    assert_eq!(env.run(&["--help"]).status.code(), Some(0));
    assert_eq!(env.run(&["bogus"]).status.code(), Some(2));
    assert_eq!(
        env.run(&["list", "--available", "--installed"])
            .status
            .code(),
        Some(2)
    );

    env.script("pacman", "#!/bin/sh\nexit 1\n");
    let output = env.run(&["install", "-y", "--json", "neovim"]);
    assert_eq!(output.status.code(), Some(1));
    let value: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("valid JSON");
    assert_eq!(value["success"], false);
    assert_eq!(value["exit_code"], 1);
}

#[test]
fn workflow_secrets_and_action_references() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    collect_yaml_files(&root.join(".github"), &mut files);
    assert!(
        !files.is_empty(),
        "no YAML file found under {}",
        root.join(".github").display()
    );

    for path in files {
        let file = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .display()
            .to_string();
        let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{file}: {error}"));
        check_workflow_text(&file, &text);
    }
}

/// Every YAML file below `directory`, so that a workflow or an action added
/// later is checked as well.
fn collect_yaml_files(directory: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    for path in paths {
        let is_yaml = matches!(
            path.extension().and_then(|extension| extension.to_str()),
            Some("yml") | Some("yaml")
        );
        if path.is_dir() {
            collect_yaml_files(&path, files);
        } else if is_yaml {
            files.push(path);
        }
    }
}

/// Check the workflow rules line by line. The files are read as text rather
/// than parsed as YAML, so the rules rely on the indentation the workflows
/// use: a job sits at two spaces, its settings at four, a job-wide environment
/// variable at six, and a step's settings at eight with the environment
/// variables of the step at ten. A secret must be handed over inside such a
/// step environment. A flag that says whether a secret exists is trusted to
/// be only that.
fn check_workflow_text(file: &str, text: &str) {
    assert!(
        !text.contains("pull_request_target"),
        "{file}: pull_request_target gives a pull request the secrets of the base branch"
    );

    let mut in_jobs = false;
    let mut job = String::new();
    let mut release_only = false;
    let mut in_step_env = false;

    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = line.len() - trimmed.len();

        if indent == 0 && trimmed == "jobs:" {
            in_jobs = true;
        }
        if in_jobs && indent == 2 && trimmed.ends_with(':') && !trimmed.contains(' ') {
            job = trimmed.trim_end_matches(':').to_string();
            release_only = false;
        }
        if in_jobs && indent == 4 && trimmed.starts_with("if: ") {
            release_only = trimmed == "if: github.event_name == 'release'";
        }

        // The environment block of a step starts at eight spaces and ends at
        // the next line that is not indented deeper than the block.
        if indent == 8 && trimmed == "env:" {
            in_step_env = true;
        } else if indent <= 8 {
            in_step_env = false;
        }

        if trimmed == "uses:" || trimmed == "- uses:" {
            panic!("{file}:{number}: a uses reference spread over two lines cannot be checked");
        }
        if let Some(uses) = trimmed
            .strip_prefix("- uses: ")
            .or_else(|| trimmed.strip_prefix("uses: "))
        {
            assert!(
                action_reference_is_pinned(uses),
                "{file}:{number}: {uses} is not pinned to a full commit hash"
            );
        }

        if !trimmed.contains("secrets.") {
            continue;
        }
        match handed_off_secret(trimmed) {
            Some(_) if !in_step_env => {
                panic!("{file}:{number}: a secret is handed over outside the environment of a step")
            }
            Some(_) if !release_only => {
                panic!(
                    "{file}:{number}: the job \"{job}\" receives a secret but is not limited to a release"
                )
            }
            Some(_) => {}
            None if only_exists_flags(trimmed) && !trimmed.starts_with("if:") => {}
            None => panic!("{file}:{number}: unexpected use of a secret: {trimmed}"),
        }
    }
}

/// Whether a `uses:` value is a local action, or a third-party action pinned
/// to a full commit hash. A version may follow the hash in a comment.
fn action_reference_is_pinned(uses: &str) -> bool {
    if uses.starts_with("./") {
        return true;
    }
    let Some((_, reference)) = uses.split_once('@') else {
        return false;
    };
    let hash = reference.split_whitespace().next().unwrap_or_default();
    hash.len() == 40
        && hash
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The secret name for a line that hands a secret to an environment variable
/// of the same name, such as `TOKEN: ${{ secrets.TOKEN }}`.
fn handed_off_secret(trimmed: &str) -> Option<&str> {
    let (name, value) = trimmed.split_once(": ")?;
    let inner = value.strip_prefix("${{ secrets.")?.strip_suffix(" }}")?;
    (name == inner).then_some(name)
}

/// Whether every secret a line mentions is only compared with the empty
/// string. Such a flag says whether a secret exists and is the only form in
/// which a job may mention a secret outside the step that receives it.
fn only_exists_flags(trimmed: &str) -> bool {
    trimmed.split("secrets.").skip(1).all(|after| {
        let name = after.split(' ').next().unwrap_or_default();
        let compared = after[name.len()..].starts_with(" != ''");
        compared && !name.is_empty() && name.chars().all(|c| c.is_ascii_uppercase() || c == '_')
    })
}
