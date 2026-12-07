// SPDX-License-Identifier: GPL-2.0-only

//! Contract tests for the public CLI/JSON/cache surfaces.
//!
//! The scenario-heavy end-to-end tests live under `tests/e2e/`. This file
//! pins the shapes automation depends on: JSON action results, error objects,
//! cache summaries, record/index round-trips and the exit-code matrix.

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
