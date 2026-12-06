// SPDX-License-Identifier: GPL-2.0-only

//! Broad end-to-end coverage for every command, backend and error path.
//!
//! The tests in `cli.rs` exercise the primary flows. This file fills in the
//! less common branches: usage errors, JSON errors, human output, cache
//! management, passthrough resolution, picker cancellation/failure, preview
//! fallbacks and the backend-specific edge cases.

mod common;

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use common::*;

fn refresh(env: &TestEnv, mode: &str) -> String {
    let output = env.run(&["cache", "refresh", "--mode", mode, "--json"]);
    assert_success(&output);
    stdout(&output)
}

fn pty_run(env: &TestEnv, args: &str, input: &str) -> std::process::Output {
    let exe = env!("CARGO_BIN_EXE_fzpm");
    let mut command = Command::new("script");
    command
        .arg("-qec")
        .arg(format!("{exe} {args}"))
        .arg("/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    env.apply_env(&mut command);
    // These helpers exercise the opt-in confirmation prompt.
    command.env("FZPM_CONFIRM", "1");
    let mut child = command.spawn().expect("spawn script");
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(input.as_bytes())
        .unwrap();
    drop(child.stdin.take());
    child.wait_with_output().expect("wait for script")
}

/// Like `pty_run`, but writes a single key and keeps stdin open so the hold
/// prompt must return without Enter or EOF.
fn pty_run_any_key(env: &TestEnv, args: &str, key: &str) -> std::process::Output {
    let exe = env!("CARGO_BIN_EXE_fzpm");
    let mut command = Command::new("script");
    command
        .arg("-qec")
        .arg(format!("{exe} {args}"))
        .arg("/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    env.apply_env(&mut command);
    let mut child = command.spawn().expect("spawn script");
    let mut stdin = child.stdin.take().expect("stdin");
    stdin.write_all(key.as_bytes()).unwrap();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if child.try_wait().expect("try_wait").is_some() {
            break;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            panic!("fzpm --hold did not exit after a single key");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    drop(stdin);
    child.wait_with_output().expect("wait for script")
}

fn fake_fzf(env: &TestEnv, body: &str) -> std::path::PathBuf {
    env.script("fake-fzf", body)
}

fn selected_fzf(env: &TestEnv, key: &str) -> std::path::PathBuf {
    fake_fzf(
        env,
        &format!("#!/bin/sh\ncat >/dev/null\nprintf 'placeholder\\t%s\\n' '{key}'\nexit 0\n"),
    )
}

#[test]
fn cli_help_version_and_conflicting_options() {
    let env = TestEnv::new();
    env.pacman_script();

    for args in [["--help"], ["--version"]] {
        let output = env.run(&args);
        assert_success(&output);
    }
    let help = stdout(&env.run(&["--help"]));
    for command in ["install", "update", "remove", "list", "search", "cache"] {
        assert!(help.contains(command), "help is missing {command}:\n{help}");
    }
    for option in ["--terminal", "--hold"] {
        assert!(help.contains(option), "help is missing {option}:\n{help}");
    }

    let cases: &[(&[&str], &str)] = &[
        (&["update", "--all", "foo"], "either package names or --all"),
        (&["list", "--available", "--installed"], "choose only one"),
        (&["list", "--available", "--updates"], "choose only one"),
        (&["list", "--installed", "--updates"], "choose only one"),
        (
            &["search", "x", "--installed", "--updates"],
            "choose only one",
        ),
        (
            &["cache", "refresh", "--mode", "bogus"],
            "unknown cache mode",
        ),
        (&["--backend", "nope", "list"], "unknown backend"),
        (&["--backend", "pacman,nope", "list"], "unknown backend"),
    ];
    for (args, needle) in cases {
        let output = env.run(args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?} should be a usage error: stdout={}\nstderr={}",
            stdout(&output),
            stderr(&output)
        );
        assert!(
            stderr(&output).contains(needle),
            "{args:?} stderr was:\n{}",
            stderr(&output)
        );
    }

    let known = env.run(&["--backend", "pacman", "cache", "path"]);
    assert_success(&known);

    // An alias must not just parse; it must select the real backend.
    env.add_sync("extra", "alias-test", "1.0-1", "alias package");
    let refreshed = env.run(&[
        "--backend",
        "arch",
        "cache",
        "refresh",
        "--mode",
        "available",
        "--json",
    ]);
    assert_success(&refreshed);
    assert_eq!(json_array(&refreshed)["total"], 1);

    // --backend accepts the same aliases and case-insensitivity as
    // FZPM_BACKENDS, including comma-separated lists.
    for alias in [
        "arch",
        "paru",
        "yay",
        "debian",
        "apt-get",
        "rpm",
        "fedora",
        "PACMAN",
        "arch,paru",
        "debian,flatpak",
    ] {
        let output = env.run(&["--backend", alias, "cache", "path"]);
        assert_success(&output);
    }
}

#[test]
fn json_errors_stay_machine_readable() {
    let env = TestEnv::new();
    // Keep a backend available so the missing-cache cases exercise the usage
    // error; the no-backend case has its own regression.
    env.pacman_script();
    let cases: &[(&[&str], i32)] = &[
        (&["--json", "--no-refresh", "list"], 2),
        (&["--json", "search", "x", "--no-refresh"], 2),
        (&["--json", "--backend", "nope", "list"], 2),
        (&["--json", "cache", "refresh", "--mode", "nope"], 2),
        (&["--json", "update", "--all", "foo"], 2),
        (&["--json", "search"], 2),
        (&["--json", "definitely-not-a-command"], 2),
    ];
    for (args, code) in cases {
        let output = env.run(args);
        assert_eq!(output.status.code(), Some(*code), "{args:?}");
        let json = json_array(&output);
        assert_eq!(json["success"], false, "{args:?}: {json}");
        assert_eq!(json["exit_code"], *code, "{args:?}: {json}");
        assert!(json["error"].as_str().unwrap_or_default().len() > 4);
        assert!(
            stderr(&output).contains("fzpm:"),
            "{args:?} stderr:\n{}",
            stderr(&output)
        );
    }
}

#[test]
fn human_list_search_limits_and_quiet() {
    let env = TestEnv::new();
    env.pacman_script();
    // A successful rootless metadata refresh keeps the list view current, so
    // the quiet test is about output suppression rather than a stale warning.
    env.checkupdates_script("2");
    env.add_sync("extra", "alpha", "1.0-1", "first alphabet package");
    env.add_sync("extra", "alphabet", "1.0-1", "second alphabet package");
    env.add_sync("extra", "beta", "2.0-1", "beta package");
    env.add_installed("beta", "1.5-1", "beta package");
    refresh(&env, "available");

    let human = env.run(&["list", "--available"]);
    assert_success(&human);
    let text = stdout(&human);
    assert!(text.contains("alpha"), "{text}");
    assert!(text.contains("beta"), "{text}");
    assert!(text.contains("[pacman]"), "{text}");
    assert!(stderr(&human).contains("3 packages"), "{}", stderr(&human));

    let limited = env.run(&["list", "--available", "--limit", "2"]);
    assert_success(&limited);
    assert_eq!(stdout(&limited).lines().count(), 2);
    assert!(stderr(&limited).contains("2 packages"));

    let quiet = env.run(&["--quiet", "list", "--available", "--limit", "1"]);
    assert_success(&quiet);
    assert_eq!(stdout(&quiet).lines().count(), 1);
    assert!(stderr(&quiet).is_empty(), "stderr:\n{}", stderr(&quiet));

    let exact = env.run(&["search", "alpha"]);
    assert_success(&exact);
    let first = stdout(&exact)
        .lines()
        .next()
        .unwrap_or_default()
        .to_string();
    assert!(first.contains("alpha"), "{first}");
    assert!(stderr(&exact).contains("2 results"));
    assert_eq!(stdout(&exact).lines().count(), 2);

    let limited_search = env.run(&["search", "alp", "--limit", "1"]);
    assert_success(&limited_search);
    assert_eq!(stdout(&limited_search).lines().count(), 1);

    let missing = env.run(&["search", "zzz-nope"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stdout(&missing).is_empty());
    assert!(stderr(&missing).contains("0 results"));

    let quiet_search = env.run(&["--quiet", "search", "beta"]);
    assert_success(&quiet_search);
    assert!(stderr(&quiet_search).is_empty());

    refresh(&env, "installed");
    let installed = env.run(&["list", "--installed"]);
    assert_success(&installed);
    assert!(
        stdout(&installed).contains("beta"),
        "{}",
        stdout(&installed)
    );
    let installed_search = env.run(&["search", "bet", "--installed"]);
    assert_success(&installed_search);
    assert!(stdout(&installed_search).contains("beta"));

    env.add_update("beta", "1.5-1", "2.0-1");
    refresh(&env, "updates");
    let updates = env.run(&["list", "--updates"]);
    assert_success(&updates);
    assert!(
        stdout(&updates).contains("1.5-1 → 2.0-1"),
        "{}",
        stdout(&updates)
    );
    let update_search = env.run(&["search", "beta", "--updates"]);
    assert_success(&update_search);
    assert!(stdout(&update_search).contains("beta"));

    // --refresh forces an explicit refresh even with a valid cache.
    let forced = env.run(&["list", "--available", "--refresh"]);
    assert_success(&forced);
}

#[test]
fn cache_info_clear_and_refresh_modes() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo package");
    env.add_installed("foo", "1.0-1", "foo package");
    env.add_update("foo", "1.0-1", "1.1-1");

    let all = env.run(&["cache", "refresh", "--json"]);
    assert_success(&all);
    let summary = json_array(&all);
    assert_eq!(summary["modes"]["available"], 1, "{summary}");
    assert_eq!(summary["modes"]["installed"], 1, "{summary}");
    assert_eq!(summary["modes"]["updates"], 1, "{summary}");
    assert_eq!(summary["refreshed"]["available"], 1, "{summary}");
    assert_eq!(summary["refreshed"]["installed"], 1, "{summary}");
    assert_eq!(summary["refreshed"]["updates"], 1, "{summary}");
    assert_eq!(summary["total"], 3, "{summary}");

    let aliases = env.run(&[
        "cache",
        "refresh",
        "--mode",
        "install,remove,update,available",
        "--json",
    ]);
    assert_success(&aliases);
    let summary = json_array(&aliases);
    assert_eq!(summary["total"], 3, "{summary}");
    assert!(summary["modes"]["available"].as_u64().is_some());

    let human = env.run(&["cache", "info"]);
    assert_success(&human);
    let text = stdout(&human);
    assert!(text.contains("fzpm cache:"), "{text}");
    assert!(text.contains("available"), "{text}");
    assert!(text.contains("pacman"), "{text}");
    assert!(text.contains("1 package"), "{text}");
    assert!(!text.contains("1 packages"), "pluralization: {text}");

    let path = env.run(&["cache", "path"]);
    assert_success(&path);
    assert!(
        stdout(&path)
            .trim()
            .starts_with(env.cache.to_str().unwrap())
    );

    let path_json = env.run(&["--json", "cache", "path"]);
    assert_success(&path_json);
    let json = json_array(&path_json);
    assert_eq!(
        json["path"],
        env.cache.join("v11").to_str().unwrap(),
        "{json}"
    );

    // A real older cache has recognizable contents; an unrelated v-shaped
    // directory in a shared FZPM_CACHE_DIR must survive.
    fs::create_dir_all(env.cache.join("v8/available")).unwrap();
    fs::write(
        env.cache.join("v8/available/meta.json"),
        br#"{"version":8,"mode":"available","updated_at":1,"count":0,"generation":"","backends":[]}"#,
    )
    .unwrap();
    fs::create_dir_all(env.cache.join("v1/unrelated")).unwrap();
    fs::write(env.cache.join("v1/unrelated/data"), b"unrelated").unwrap();
    fs::create_dir_all(env.cache.join("v1/available")).unwrap();
    fs::write(env.cache.join("v1/available/data"), b"unrelated").unwrap();
    fs::create_dir_all(env.cache.join("v7/pacman-sync")).unwrap();
    fs::write(env.cache.join("v7/pacman-sync/fresh"), b"ok").unwrap();
    fs::write(env.cache.join("v7/.fzpm-cache"), b"fzpm\n").unwrap();
    fs::create_dir_all(env.cache.join("v3/pacman-sync")).unwrap();
    fs::create_dir_all(env.cache.join("v2/pacman-sync")).unwrap();
    fs::write(env.cache.join("v2/pacman-sync/fresh"), b"ok").unwrap();
    fs::create_dir_all(env.cache.join("v9/available")).unwrap();
    fs::write(env.cache.join("v9/available/.lock"), b"").unwrap();
    fs::create_dir_all(env.cache.join("v10/pacman-sync")).unwrap();
    fs::write(env.cache.join("v10/pacman-sync/checkupdates.lock"), b"").unwrap();
    fs::write(env.cache.join("v1/generation"), b"2024-01-01").unwrap();
    fs::create_dir_all(env.cache.join("v6/available")).unwrap();
    fs::write(
        env.cache.join("v6/available/index.tsv"),
        b"foo\tpacman:::foo\n",
    )
    .unwrap();
    fs::create_dir_all(env.cache.join("v4/available")).unwrap();
    fs::write(
        env.cache.join("v4/available/index.tsv"),
        b"unrelated\tnotfzpm:::thing\n",
    )
    .unwrap();
    fs::create_dir_all(env.cache.join("v5/available/records")).unwrap();
    let record =
        fzpm::model::Package::new(fzpm::model::BackendId::Pacman, "extra", "", "foo", "1.0-1");
    fs::write(
        env.cache.join("v5/available/records/001.tsv"),
        format!("{}\n", record.record_line()),
    )
    .unwrap();
    fs::write(env.cache.join("keep-me.txt"), b"unrelated").unwrap();

    let dry = env.run(&["--dry-run", "--json", "cache", "clear"]);
    assert_success(&dry);
    let json = json_array(&dry);
    assert_eq!(json["cleared"], false, "{json}");
    assert_eq!(json["dry_run"], true, "{json}");
    assert!(env.cache.join("v11").exists(), "dry run deleted the cache");
    assert!(
        env.cache.join("v8").exists(),
        "dry run deleted an old cache"
    );

    let cleared = env.run(&["cache", "clear"]);
    assert_success(&cleared);
    assert!(stdout(&cleared).contains("Cache cleared."));
    assert!(!env.cache.join("v11").exists());
    assert!(
        !env.cache.join("v8").exists(),
        "cache clear must remove older fzpm cache versions too"
    );
    assert!(
        !env.cache.join("v7").exists()
            && !env.cache.join("v6").exists()
            && !env.cache.join("v5").exists()
            && !env.cache.join("v10").exists()
            && !env.cache.join("v2").exists(),
        "cache clear must remove recognizable interrupted caches too"
    );
    assert!(
        env.cache.join("v1/unrelated/data").exists()
            && env.cache.join("v3").exists()
            && env.cache.join("v4").exists()
            && env.cache.join("v9").exists(),
        "cache clear must not delete unrelated or unverifiable v-shaped directories"
    );
    assert!(
        env.cache.join("keep-me.txt").exists(),
        "cache clear must not delete unrelated files in an overridden cache root"
    );
    assert!(
        !env.cache.join(".root.lock").exists(),
        "cache clear must not leave a root lock artifact behind"
    );
    let parent_artifacts: Vec<String> = fs::read_dir(env.cache.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with(".fzpm-root-"))
        .collect();
    assert!(
        parent_artifacts.is_empty(),
        "cache clear left root lock artifacts beside the cache: {parent_artifacts:?}"
    );

    // A regular file named like the current version is not fzpm's cache.
    fs::write(env.cache.join("v11"), b"unrelated").unwrap();
    let cleared_json = env.run(&["--json", "cache", "clear"]);
    assert_success(&cleared_json);
    let json = json_array(&cleared_json);
    assert_eq!(json["cleared"], false, "{json}");
    assert_eq!(json["removed"], 0, "{json}");
    assert_eq!(
        json["path"],
        env.cache.join("v11").to_str().unwrap(),
        "{json}"
    );
    assert!(
        env.cache.join("v11").is_file(),
        "cache clear deleted an unrelated file named v11"
    );

    let info = env.run(&["cache", "info", "--json"]);
    assert_success(&info);
    let json = json_array(&info);
    assert_eq!(json.as_array().unwrap().len(), 3);
    for mode in json.as_array().unwrap() {
        assert_eq!(mode["count"], 0, "{mode}");
        assert_eq!(mode["updated_at"], serde_json::Value::Null);
    }
}

#[test]
fn cache_clear_reports_an_unreadable_cache_root() {
    let env = TestEnv::new();
    let blocker = env.dir.path().join("cache-root-file");
    fs::write(&blocker, b"not a directory").unwrap();
    let output = env.run_with_env(
        &["--json", "cache", "clear"],
        &[("FZPM_CACHE_DIR", blocker.to_str().unwrap())],
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout:\n{}\nstderr:\n{}",
        stdout(&output),
        stderr(&output)
    );
    let json = json_array(&output);
    assert_eq!(json["success"], false, "{json}");
    assert_eq!(json["exit_code"], 1, "{json}");
    assert!(
        !json["error"].as_str().unwrap_or_default().is_empty(),
        "{json}"
    );
    assert!(
        stderr(&output).contains("fzpm:"),
        "the failure must also be visible to humans:\n{}",
        stderr(&output)
    );
}

#[test]
fn missing_cache_with_no_refresh_and_no_backends() {
    let env = TestEnv::new();
    env.pacman_script();

    let cases: &[&[&str]] = &[
        &["--no-refresh", "list"],
        &["--no-refresh", "search", "x"],
        &["--no-refresh", "install"],
        &["--no-refresh", "remove"],
        &["--no-refresh", "update"],
    ];
    for args in cases {
        let output = env.run(args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: stdout={}\nstderr={}",
            stdout(&output),
            stderr(&output)
        );
        assert!(
            stderr(&output).contains("--no-refresh"),
            "{args:?}: {}",
            stderr(&output)
        );
        // Installed listings do not need a privileged metadata refresh, so
        // only the available/update views should name the sudo blocker.
        if args.contains(&"remove") {
            assert!(
                !stderr(&output).contains("FZPM_NO_SUDO"),
                "{args:?} must not blame disabled sudo for an unprivileged view:\n{}",
                stderr(&output)
            );
        } else {
            assert!(
                stderr(&output).contains("FZPM_NO_SUDO"),
                "{args:?} must name the disabled-sudo blocker:\n{}",
                stderr(&output)
            );
        }
    }

    // A full upgrade does not need an update cache: the sysupgrade refreshes
    // metadata itself. It still needs confirmation when FZPM_CONFIRM=1.
    let all = env.run(&["--yes", "--no-refresh", "update", "--all"]);
    assert_success(&all);
    assert!(
        stdout(&all).contains("Running a full upgrade so the package managers"),
        "{}",
        stdout(&all)
    );

    let none = env.run_with_env(&["list", "--available", "--json"], &[("FZPM_BACKENDS", "")]);
    assert_eq!(none.status.code(), Some(1), "stderr={}", stderr(&none));
    assert!(
        stderr(&none).contains("no enabled package manager backend"),
        "{}",
        stderr(&none)
    );

    let none_all = env.run_with_env(&["--yes", "update", "--all"], &[("FZPM_BACKENDS", "")]);
    assert_eq!(
        none_all.status.code(),
        Some(1),
        "stderr={}",
        stderr(&none_all)
    );
    assert!(
        stderr(&none_all).contains("no enabled package manager backend"),
        "{}",
        stderr(&none_all)
    );

    // A missing backend is not a missing cache: suggesting `cache refresh`
    // would only send the user to a command that fails for the same reason.
    let missing = env.dir.path().join("missing-flatpak");
    let no_backend = env.run_with_env(
        &["--no-refresh", "list", "--available"],
        &[
            ("FZPM_BACKENDS", "flatpak"),
            ("FZPM_FLATPAK_CMD", missing.to_str().unwrap()),
        ],
    );
    assert_eq!(
        no_backend.status.code(),
        Some(1),
        "stderr={}",
        stderr(&no_backend)
    );
    let err = stderr(&no_backend);
    assert!(
        err.contains("no enabled package manager backend"),
        "the error must name the missing backend, not the cache:\n{err}"
    );
    assert!(
        !err.contains("cache refresh --mode"),
        "the error must not suggest a refresh that also fails:\n{err}"
    );
}

#[test]
fn failing_backend_is_reported_and_cached_without_data() {
    let env = TestEnv::new();
    env.script(
        "pacman",
        "#!/bin/sh\necho 'pacman -Slq broke' >&2\nexit 3\n",
    );
    env.script("checkupdates", "#!/bin/sh\nexit 1\n");

    let refreshed = env.run(&["cache", "refresh", "--mode", "available", "--json"]);
    assert_eq!(refreshed.status.code(), Some(1), "{}", stderr(&refreshed));
    let summary = json_array(&refreshed);
    assert_eq!(summary["success"], false, "{summary}");
    assert!(
        summary["error"]
            .as_str()
            .is_some_and(|error| error.contains("no enabled backend")),
        "{summary}"
    );
    assert_eq!(summary["total"], 0);
    assert_eq!(summary["stale"]["available"], true);
    assert!(
        stderr(&refreshed).contains("pacman -Slq failed"),
        "stderr:\n{}",
        stderr(&refreshed)
    );
    assert!(
        stderr(&refreshed).contains("available cache is stale"),
        "a failed refresh must report that the cache stayed stale:\n{}",
        stderr(&refreshed)
    );

    // A failed attempt produced no data, so an empty list is not a current
    // "nothing to install" answer.
    let listed = env.run(&["list", "--available", "--json"]);
    assert_eq!(listed.status.code(), Some(1), "{}", stderr(&listed));
    assert!(
        stderr(&listed).contains("empty and incomplete"),
        "an empty failed refresh must be reported as incomplete:\n{}",
        stderr(&listed)
    );

    // A failed attempt produced no data, so with refreshing disabled this is
    // not a valid empty snapshot; it must be reported as a missing cache.
    let no_refresh = env.run(&["--no-refresh", "list", "--available", "--json"]);
    assert_eq!(no_refresh.status.code(), Some(2), "{}", stderr(&no_refresh));
    assert!(
        stderr(&no_refresh).contains("enabled backends"),
        "{}",
        stderr(&no_refresh)
    );

    let human = env.run(&["cache", "info"]);
    assert_success(&human);
    assert!(stdout(&human).contains("error:"), "{}", stdout(&human));

    let searched = env.run(&["search", "anything"]);
    assert_eq!(searched.status.code(), Some(1));
}

#[test]
fn no_refresh_rejects_an_explicit_cache_refresh() {
    let env = TestEnv::new();
    env.pacman_script();
    env.clear_log();

    let output = env.run(&["--no-refresh", "cache", "refresh", "--mode", "available"]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "stdout:\n{}\nstderr:\n{}",
        stdout(&output),
        stderr(&output)
    );
    assert!(
        stderr(&output).contains("--no-refresh"),
        "the usage error must name the conflicting flag:\n{}",
        stderr(&output)
    );
    assert!(
        env.log_contents().is_empty(),
        "--no-refresh must not run a package manager:\n{}",
        env.log_contents()
    );

    // `list --refresh` and `search --refresh` are explicit rebuilds too, so
    // they reject the contradictory combination before touching the cache.
    for args in [
        &["--no-refresh", "list", "--refresh"][..],
        &["--no-refresh", "search", "foo", "--refresh"][..],
    ] {
        let output = env.run(args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}\nstdout:\n{}\nstderr:\n{}",
            stdout(&output),
            stderr(&output)
        );
        assert!(
            stderr(&output).contains("--refresh") && stderr(&output).contains("--no-refresh"),
            "{args:?} must name both flags:\n{}",
            stderr(&output)
        );
    }
    assert!(
        env.log_contents().is_empty(),
        "a contradictory explicit refresh must not run a package manager:\n{}",
        env.log_contents()
    );
}

#[test]
fn skipped_privileged_metadata_refresh_is_not_reported_as_no_updates() {
    let env = TestEnv::new();
    let dnf = env.script(
        "dnf-metadata-skip",
        "#!/bin/sh\ncase \" $* \" in\n  *\" makecache \"*) exit 7 ;;\nesac\nexit 0\n",
    );
    let envs = [
        ("FZPM_BACKENDS", "dnf"),
        ("FZPM_DNF_CMD", dnf.to_str().unwrap()),
        ("FZPM_NO_SUDO", "1"),
    ];

    let refreshed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &envs);
    assert_success(&refreshed);
    let summary = json_array(&refreshed);
    assert_eq!(summary["metadata_stale"]["updates"], true, "{summary}");
    assert!(
        stderr(&refreshed).contains("metadata that was not refreshed"),
        "the refresh must warn that it reused existing metadata:\n{}",
        stderr(&refreshed)
    );

    let update = env.run_with_env(&["update"], &envs);
    assert_ne!(
        update.status.code(),
        Some(0),
        "an empty view with skipped metadata must not exit successfully; stdout:\n{}\nstderr:\n{}",
        stdout(&update),
        stderr(&update)
    );
    assert!(
        !stdout(&update).contains("No updates available."),
        "an empty view with skipped metadata must not claim there are no updates:\n{}",
        stdout(&update)
    );
    assert!(
        stderr(&update).contains("metadata refresh was skipped")
            || stderr(&update).contains("did not refresh successfully"),
        "the error must name the skipped metadata refresh:\n{}",
        stderr(&update)
    );
    assert!(
        stderr(&update).contains("FZPM_NO_SUDO"),
        "the remedy must name the disabled-sudo blocker instead of recommending an impossible refresh:\n{}",
        stderr(&update)
    );

    let no_refresh_update = env.run_with_env(&["--no-refresh", "update"], &envs);
    assert_eq!(
        no_refresh_update.status.code(),
        Some(2),
        "stdout:\n{}\nstderr:\n{}",
        stdout(&no_refresh_update),
        stderr(&no_refresh_update)
    );
    let err = stderr(&no_refresh_update);
    assert!(
        err.contains("--no-refresh") && err.contains("FZPM_NO_SUDO"),
        "the no-refresh remedy must name both blockers:\n{err}"
    );

    // Non-interactive views must not turn the same empty cache into a normal
    // "no updates" answer.
    for args in [
        &["--no-refresh", "list", "--updates", "--json"][..],
        &["--no-refresh", "search", "anything", "--updates", "--json"][..],
    ] {
        let output = env.run_with_env(args, &envs);
        assert_eq!(
            output.status.code(),
            Some(2),
            "args {args:?} must reject an empty metadata-stale view; stdout:\n{}\nstderr:\n{}",
            stdout(&output),
            stderr(&output)
        );
        assert!(
            stderr(&output).contains("metadata"),
            "args {args:?} must explain the skipped metadata refresh:\n{}",
            stderr(&output)
        );
    }

    let available = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &envs,
    );
    assert_success(&available);
    assert_eq!(
        json_array(&available)["metadata_stale"]["available"],
        true,
        "{}",
        stdout(&available)
    );
    let install = env.run_with_env(&["install"], &envs);
    assert_ne!(
        install.status.code(),
        Some(0),
        "an empty available picker must not hide the skipped metadata refresh; stdout:\n{}\nstderr:\n{}",
        stdout(&install),
        stderr(&install)
    );
    assert!(
        !stdout(&install).contains("no packages were found"),
        "the empty available view must not be reported as a genuine empty result:\n{}",
        stdout(&install)
    );
}

#[test]
fn filtered_refresh_and_picker_preserve_metadata_staleness() {
    let env = TestEnv::new();
    env.pacman_script();
    env.checkupdates_script("2");
    let dnf = env.script(
        "dnf-meta-preserve",
        r#"#!/bin/sh
case " $* " in
  *" makecache "*) exit 7 ;;
  *" check-update "*) printf 'foo.x86_64 1.1-1 updates\n' ;;
  *" repoquery --installed "*) printf 'foo\t1.0-1\n' ;;
  *" repoquery --available "*) printf 'foo\t2.0-1\tfoo\tupdates\t100\t100\thttps://example.com\tMIT\tx86_64\n' ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "pacman,dnf"),
        ("FZPM_DNF_CMD", dnf.to_str().unwrap()),
        ("FZPM_NO_SUDO", "1"),
    ];
    let refreshed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &envs);
    assert_success(&refreshed);
    assert_eq!(
        json_array(&refreshed)["metadata_stale"]["updates"],
        true,
        "{}",
        stdout(&refreshed)
    );

    // A filtered refresh cannot rebuild dnf, so the preserved statistic must
    // keep saying that dnf's privileged metadata refresh is still missing.
    let filtered = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "cache",
            "refresh",
            "--mode",
            "updates",
            "--json",
        ],
        &envs,
    );
    assert_success(&filtered);
    let info = env.run_with_env(&["cache", "info", "--json"], &envs);
    assert_success(&info);
    let json = json_array(&info);
    let updates = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "updates")
        .expect("updates cache info");
    let dnf_stat = updates["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stat| stat["backend"] == "dnf")
        .expect("preserved dnf statistic");
    assert_eq!(
        dnf_stat["metadata_stale"], true,
        "a filtered refresh lost the dnf metadata flag: {updates}"
    );

    // Make the next cache write observable even if the first refresh happened
    // in the same second as the picker.
    let meta_path = env.cache.join("v11/updates/meta.json");
    let mut meta: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&meta_path).unwrap()).unwrap();
    meta["updated_at"] = serde_json::json!(1);
    fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();

    // A rootless picker background refresh must preserve the same signal.
    let fzf = fake_fzf(&env, "#!/bin/sh\ncat >/dev/null\nsleep 1.5\nexit 1\n");
    let picker = env.run_with_env(
        &["update"],
        &[
            ("FZPM_BACKENDS", "pacman,dnf"),
            ("FZPM_DNF_CMD", dnf.to_str().unwrap()),
            ("FZPM_NO_SUDO", "1"),
            ("FZPM_FZF_CMD", fzf.to_str().unwrap()),
        ],
    );
    assert_eq!(picker.status.code(), Some(130), "{}", stderr(&picker));
    let info = env.run_with_env(&["cache", "info", "--json"], &envs);
    assert_success(&info);
    let json = json_array(&info);
    let updates = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "updates")
        .expect("updates cache info after picker");
    let dnf_stat = updates["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stat| stat["backend"] == "dnf")
        .expect("dnf statistic after picker");
    assert_eq!(
        dnf_stat["metadata_stale"], true,
        "the picker refresh lost the dnf metadata flag: {updates}"
    );
    assert!(
        dnf_stat["note"]
            .as_str()
            .is_some_and(|note| note.contains("metadata not refreshed")),
        "the picker refresh lost the human-visible metadata note: {updates}"
    );
    assert!(
        updates["updated_at"].as_i64().unwrap_or(0) > 1,
        "the picker did not write the cache, so this test did not exercise its metadata path: {updates}"
    );
}

#[test]
fn stale_empty_picker_views_refresh_before_erroring() {
    // An empty snapshot that a later action made stale is not a valid "nothing
    // installed/available" answer; the picker must rebuild it first.
    let env = TestEnv::new();
    env.pacman_script();
    let primed = env.run(&["cache", "refresh", "--mode", "available", "--json"]);
    assert_success(&primed);
    assert_eq!(json_array(&primed)["total"], 0);
    let bumped = env.run(&["--yes", "install", "pacman:foo"]);
    assert_success(&bumped);
    env.add_sync("extra", "foo", "1.0-1", "foo");

    let input = env.dir.path().join("install-input.tsv");
    let fzf = fake_fzf(
        &env,
        &format!("#!/bin/sh\ncat > '{}'\nexit 130\n", input.to_string_lossy()),
    );
    let install = env.run_with_env(&["install"], &[("FZPM_FZF_CMD", fzf.to_str().unwrap())]);
    assert_eq!(install.status.code(), Some(130), "{}", stderr(&install));
    let listed = fs::read_to_string(&input).unwrap();
    assert!(
        listed.contains("foo"),
        "the stale empty available cache was not rebuilt before opening the picker:\n{listed}"
    );

    let remove_env = TestEnv::new();
    remove_env.pacman_script();
    let primed = remove_env.run(&["cache", "refresh", "--mode", "installed", "--json"]);
    assert_success(&primed);
    assert_eq!(json_array(&primed)["total"], 0);
    let bumped = remove_env.run(&["--yes", "remove", "pacman:foo"]);
    assert_success(&bumped);
    remove_env.add_installed("foo", "1.0-1", "foo");

    let input = remove_env.dir.path().join("remove-input.tsv");
    let fzf = fake_fzf(
        &remove_env,
        &format!("#!/bin/sh\ncat > '{}'\nexit 130\n", input.to_string_lossy()),
    );
    let remove = remove_env.run_with_env(&["remove"], &[("FZPM_FZF_CMD", fzf.to_str().unwrap())]);
    assert_eq!(remove.status.code(), Some(130), "{}", stderr(&remove));
    let listed = fs::read_to_string(&input).unwrap();
    assert!(
        listed.contains("foo"),
        "the stale empty installed cache was not rebuilt before opening the picker:\n{listed}"
    );
}

#[test]
fn stale_empty_install_and_remove_without_refresh_name_the_stale_cache() {
    let env = TestEnv::new();
    env.pacman_script();
    let primed = env.run(&["cache", "refresh", "--mode", "available", "--json"]);
    assert_success(&primed);
    assert_eq!(json_array(&primed)["total"], 0);

    // Bump the generation without rebuilding the empty available cache, then
    // ask for the install picker with refreshing disabled.
    let bumped = env.run(&["--no-refresh", "--yes", "install", "pacman:foo"]);
    assert_success(&bumped);
    let install = env.run(&["--no-refresh", "install"]);
    assert_eq!(
        install.status.code(),
        Some(2),
        "stdout:\n{}\nstderr:\n{}",
        stdout(&install),
        stderr(&install)
    );
    let err = stderr(&install);
    assert!(
        err.contains("stale") && err.contains("cache refresh --mode available"),
        "a stale empty available view must name the stale cache and its remedy:\n{err}"
    );
    assert!(
        !err.contains("no packages were found"),
        "a stale empty cache must not be reported as a genuine empty view:\n{err}"
    );

    let remove_env = TestEnv::new();
    remove_env.pacman_script();
    let primed = remove_env.run(&["cache", "refresh", "--mode", "installed", "--json"]);
    assert_success(&primed);
    assert_eq!(json_array(&primed)["total"], 0);
    let bumped = remove_env.run(&["--no-refresh", "--yes", "remove", "pacman:foo"]);
    assert_success(&bumped);
    let remove = remove_env.run(&["--no-refresh", "remove"]);
    assert_eq!(
        remove.status.code(),
        Some(2),
        "stdout:\n{}\nstderr:\n{}",
        stdout(&remove),
        stderr(&remove)
    );
    let err = stderr(&remove);
    assert!(
        err.contains("stale") && err.contains("cache refresh --mode installed"),
        "a stale empty installed view must name the stale cache and its remedy:\n{err}"
    );
    assert!(
        !err.contains("no installed packages were found"),
        "a stale empty cache must not be reported as a genuine empty view:\n{err}"
    );
}

#[test]
fn explicit_passthrough_dedup_and_backend_priority() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.add_sync("extra", "foo", "1.0-1", "repo foo");
    refresh(&env, "available");

    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&primed);

    let plain = env.run_with_env(&["--yes", "--dry-run", "install", "foo"], &both);
    assert_success(&plain);
    assert!(
        stdout(&plain).contains("pacman -S --needed --noconfirm -- foo"),
        "{}",
        stdout(&plain)
    );

    let explicit = env.run_with_env(&["--yes", "--dry-run", "install", "pacman:foo"], &both);
    assert_success(&explicit);
    assert!(stdout(&explicit).contains("pacman -S --needed --noconfirm -- foo"));

    let forced = env.run_with_env(&["--yes", "--dry-run", "install", "aur:foo"], &both);
    assert_success(&forced);
    assert!(
        stdout(&forced).contains("paru -S --refresh --sudoloop --aur --needed --noconfirm -- foo"),
        "{}",
        stdout(&forced)
    );

    let duplicate = env.run_with_env(
        &["--yes", "--json", "--dry-run", "install", "foo", "foo"],
        &both,
    );
    assert_success(&duplicate);
    assert_eq!(
        json_array(&duplicate)["packages"].as_array().unwrap().len(),
        1
    );

    let missing = env.run_with_env(&["--yes", "--dry-run", "install", "not-in-cache"], &both);
    assert_success(&missing);
    assert!(
        stderr(&missing).contains("passing it directly to pacman"),
        "stderr:\n{}",
        stderr(&missing)
    );
    assert!(stdout(&missing).contains("not-in-cache"));

    env.clear_log();
    let no_refresh = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "install",
            "also-missing",
        ],
        &both,
    );
    assert_success(&no_refresh);
    assert!(
        !env.log_contents().contains("-Slq"),
        "{}",
        env.log_contents()
    );
    assert!(stdout(&no_refresh).contains("also-missing"));

    for action in ["remove", "update"] {
        let missing = env.run_with_env(
            &["--no-refresh", "--yes", "--dry-run", action, "ghost"],
            &both,
        );
        assert_eq!(missing.status.code(), Some(2), "{}", stderr(&missing));
        assert!(
            stderr(&missing).contains("installed cache is missing or stale"),
            "{}",
            stderr(&missing)
        );
    }

    let no_backend = env.run_with_env(
        &["--no-refresh", "--yes", "install", "ghost"],
        &[("FZPM_BACKENDS", "")],
    );
    assert_eq!(no_backend.status.code(), Some(1));
    assert!(
        stderr(&no_backend).contains("no backend available"),
        "{}",
        stderr(&no_backend)
    );
}

#[test]
fn failed_action_returns_json_error_and_marks_cache_stale() {
    let env = TestEnv::new();
    env.script(
        "pacman",
        r#"#!/bin/sh
case "$1" in
  -Slq) cat "$FZPM_TEST_SL" 2>/dev/null; exit 0 ;;
  -Qu) cat "$FZPM_TEST_QU" 2>/dev/null; exit 0 ;;
  -S) echo "cannot install" >&2; exit 5 ;;
  *) exit 0 ;;
esac
"#,
    );
    env.add_sync("extra", "foo", "1.0-1", "foo package");
    refresh(&env, "available");

    let failed = env.run(&["--yes", "--json", "install", "foo"]);
    assert_eq!(failed.status.code(), Some(1), "stdout={}", stdout(&failed));
    let json = json_array(&failed);
    assert_eq!(json["success"], false, "{json}");
    assert_eq!(json["exit_code"], 1, "{json}");
    assert_eq!(json["commands"][1]["exit_code"], 5, "{json}");
    assert!(stderr(&failed).contains("cannot install"));
    assert!(stderr(&failed).contains("error: pacman command failed"));

    let info = env.run(&["cache", "info", "--json"]);
    assert_success(&info);
    let json = json_array(&info);
    let available = json
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["mode"] == "available")
        .unwrap();
    assert_eq!(
        available["stale"], true,
        "even a failed plan may have changed the system: {json}"
    );
}

#[test]
fn non_interactive_update_and_remove_prompt_only_when_configured() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");
    refresh(&env, "available");
    refresh(&env, "installed");
    refresh(&env, "updates");

    // Unconfigured runs proceed without a prompt.
    let update = env.run(&["update", "foo"]);
    assert_success(&update);
    assert!(
        !stdout(&update).contains("Proceed with update?"),
        "{}",
        stdout(&update)
    );
    assert!(
        env.log_contents()
            .contains("pacman -S --needed --noconfirm -- foo"),
        "the default update must run the package command:\n{}",
        env.log_contents()
    );

    env.clear_log();
    let remove = env.run(&["remove", "foo"]);
    assert_success(&remove);
    assert!(
        !stdout(&remove).contains("Proceed with removal?"),
        "{}",
        stdout(&remove)
    );
    assert!(
        env.log_contents().contains("pacman -Rs --noconfirm -- foo"),
        "the default remove must run the package command:\n{}",
        env.log_contents()
    );

    // FZPM_CONFIRM restores the refusal when there is no terminal to prompt on.
    env.clear_log();
    let update = env.run_with_env(&["update", "foo"], &[("FZPM_CONFIRM", "1")]);
    assert_eq!(update.status.code(), Some(2));
    assert!(
        stderr(&update).contains("refusing to update"),
        "{}",
        stderr(&update)
    );

    let remove = env.run_with_env(&["remove", "foo"], &[("FZPM_CONFIRM", "1")]);
    assert_eq!(remove.status.code(), Some(2));
    assert!(
        stderr(&remove).contains("refusing to remove"),
        "{}",
        stderr(&remove)
    );
    let log = env.log_contents();
    assert!(
        !log.contains("pacman -S") && !log.contains("pacman -R"),
        "a configured prompt must not run a package action:\n{log}"
    );
}

#[test]
fn pty_decline_and_accept_update_and_remove() {
    if !has_program("script") {
        eprintln!("skipping: `script` is not available for the pty test");
        return;
    }
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");
    refresh(&env, "updates");
    refresh(&env, "installed");

    env.clear_log();
    let declined = pty_run(&env, "update foo", "n\n");
    let text = format!("{}{}", stdout(&declined), stderr(&declined));
    assert!(
        text.contains("Update declined. Nothing was changed."),
        "{text}"
    );
    assert!(env.log_contents().is_empty(), "{}", env.log_contents());

    let accepted = pty_run(&env, "update foo", "y\n");
    let text = format!("{}{}", stdout(&accepted), stderr(&accepted));
    assert!(text.contains("Update complete (1 package)."), "{text}");
    assert!(
        env.log_contents()
            .contains("pacman -S --needed --noconfirm -- foo"),
        "{}",
        env.log_contents()
    );

    env.clear_log();
    let declined_remove = pty_run(&env, "remove foo", "n\n");
    let text = format!("{}{}", stdout(&declined_remove), stderr(&declined_remove));
    assert!(
        text.contains("Removal declined. Nothing was removed."),
        "{text}"
    );
    assert!(env.log_contents().is_empty());

    let accepted_remove = pty_run(&env, "remove foo", "y\n");
    let text = format!("{}{}", stdout(&accepted_remove), stderr(&accepted_remove));
    assert!(text.contains("Removal complete (1 package)."), "{text}");
    assert!(
        env.log_contents().contains("pacman -Rs --noconfirm -- foo"),
        "{}",
        env.log_contents()
    );
}

#[test]
fn pty_hold_exits_on_any_key() {
    if !has_program("script") {
        eprintln!("skipping: `script` is not available for the pty test");
        return;
    }
    let env = TestEnv::new();
    let output = pty_run_any_key(&env, "--hold cache path", "x");
    assert_success(&output);
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(text.contains("Press any key to close."), "{text}");
}

#[test]
fn preview_all_unknown_aur_missing_custom_and_errors() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&refreshed);

    let all = env.run(&["__preview", "__all__"]);
    assert_success(&all);
    assert!(stdout(&all).contains("ALL — update everything"));
    assert!(
        stdout(&all).contains("The following non-interactive commands make up the full upgrade"),
        "{}",
        stdout(&all)
    );
    assert!(
        stdout(&all).contains("pacman -Syu --noconfirm"),
        "{}",
        stdout(&all)
    );
    assert!(
        !stdout(&all).contains("flatpak"),
        "the ALL card must not advertise an undetected backend:\n{}",
        stdout(&all)
    );

    // The card and the action share `sudo::final_argv`, so a plan that needs
    // root must show the wrapper as well as the credentials explanation.
    let sudo_card = env.run_with_env(&["__preview", "__all__"], &[("FZPM_NO_SUDO", "")]);
    assert_success(&sudo_card);
    let sudo_text = stdout(&sudo_card);
    assert!(
        sudo_text.contains("sudo -- ") && sudo_text.contains("pacman -Syu --noconfirm"),
        "the ALL card must show the executed sudo wrapper:\n{sudo_text}"
    );
    assert!(
        sudo_text.contains("A real run asks for administrator credentials once when needed."),
        "the ALL card must explain the credentials prompt:\n{sudo_text}"
    );

    // An enabled-but-unavailable backend must be excluded by detection, not
    // merely by the backend filter.
    let missing_flatpak = env.dir.path().join("missing-flatpak");
    let undetected = env.run_with_env(
        &["__preview", "__all__"],
        &[
            ("FZPM_BACKENDS", "pacman,flatpak"),
            ("FZPM_FLATPAK_CMD", missing_flatpak.to_str().unwrap()),
        ],
    );
    assert_success(&undetected);
    assert!(
        stdout(&undetected).contains("pacman -Syu --noconfirm"),
        "{}",
        stdout(&undetected)
    );
    assert!(
        !stdout(&undetected).contains("flatpak"),
        "the ALL card advertised an enabled backend that is not installed:\n{}",
        stdout(&undetected)
    );

    // With a helper, the AUR sysupgrade already covers repository packages,
    // so advertising a second `pacman -Syu` would describe a double upgrade.
    let both_all = env.run_with_env(&["__preview", "__all__"], &both);
    assert_success(&both_all);
    let both_text = stdout(&both_all);
    assert!(
        both_text.contains("The AUR helper upgrades repositories and AUR packages"),
        "the card must explain why pacman is not listed separately:\n{both_text}"
    );
    assert!(both_text.contains("paru"), "{both_text}");
    assert!(
        both_text.contains("-Syu --sudoloop --noconfirm"),
        "{both_text}"
    );
    assert!(
        !both_text.contains("pacman -Syu"),
        "an available AUR helper must replace the pacman sysupgrade:\n{both_text}"
    );
    assert!(
        both_text.contains("pacman is not listed separately"),
        "the card must explain why pacman has no command of its own:\n{both_text}"
    );
    assert!(!both_text.contains("flatpak"), "{both_text}");

    let aur_only = env.run_with_env(
        &["__preview", "__all__"],
        &[
            ("FZPM_BACKENDS", "aur"),
            ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
        ],
    );
    assert_success(&aur_only);
    assert!(
        stdout(&aur_only)
            .contains("The AUR helper upgrades repository packages as well as AUR packages"),
        "an AUR-only full upgrade must disclose the repository packages it also updates:\n{}",
        stdout(&aur_only)
    );

    let filtered = env.run_with_env(&["--backend", "pacman", "__preview", "__all__"], &both);
    assert_success(&filtered);
    assert!(
        stdout(&filtered).contains("pacman -Syu --noconfirm"),
        "{}",
        stdout(&filtered)
    );
    assert!(
        !stdout(&filtered).contains("paru"),
        "the explicit backend filter must also apply to a direct preview:\n{}",
        stdout(&filtered)
    );

    let none = env.run_with_env(&["__preview", "__all__"], &[("FZPM_BACKENDS", "")]);
    assert_success(&none);
    assert!(
        stdout(&none).contains("No supported package manager backend is enabled and available."),
        "{}",
        stdout(&none)
    );

    let unknown = env.run(&["__preview", "pacman:::does-not-exist"]);
    assert_success(&unknown);
    assert!(stdout(&unknown).contains("Package details are not available yet."));
    assert!(stdout(&unknown).contains("Key: pacman:::does-not-exist"));

    let disabled = env.run_with_env(
        &["__preview", "pacman:::foo"],
        &[("FZPM_BACKENDS", "flatpak")],
    );
    assert_success(&disabled);
    assert!(
        stdout(&disabled).contains("hidden because the pacman backend is not enabled"),
        "{}",
        stdout(&disabled)
    );

    // Force the AUR helper lookup to fail with an empty PATH. (The host may
    // have paru installed, so /usr/bin would still be found.)
    let empty_bin = env.dir.path().join("empty-bin");
    fs::create_dir_all(&empty_bin).unwrap();
    let no_helper = env.run_with_env(
        &["__preview", "aur:aur::slow-aur"],
        &[
            ("FZPM_BACKENDS", "aur"),
            ("PATH", empty_bin.to_str().unwrap()),
            ("FZPM_AUR_HELPER", ""),
        ],
    );
    assert_success(&no_helper);
    assert!(
        stdout(&no_helper).contains("No AUR helper is available."),
        "{}",
        stdout(&no_helper)
    );
    assert!(stdout(&no_helper).contains("https://aur.archlinux.org/packages/slow-aur"));

    // A custom backend record is resolvable through the session index but has
    // no manager stanza, so the preview explains that instead of panicking.
    let mut pkg = fzpm::model::Package::new(
        fzpm::model::BackendId::Custom("custom".into()),
        "elsewhere",
        "",
        "thing",
        "1",
    );
    pkg.description = "custom package".into();
    let session = env.dir.path().join("custom-session.tsv");
    fs::write(&session, pkg.record_line() + "\n").unwrap();
    let custom = env.run_with_env(
        &["__preview", &pkg.key],
        &[("FZPM_SESSION_INDEX", session.to_str().unwrap())],
    );
    assert_success(&custom);
    assert!(
        stdout(&custom).contains("No preview is available for thing."),
        "{}",
        stdout(&custom)
    );

    // A failing manager still prints the manager's own stderr verbatim, and a
    // successful stanza without a trailing newline gets one added.
    let failure_env = TestEnv::new();
    failure_env.script(
        "pacman",
        r#"#!/bin/sh
case "$1" in
  -Slq) echo foo; exit 0 ;;
  -Sii) printf 'manager says no' >&2; exit 7 ;;
  *) exit 0 ;;
esac
"#,
    );
    failure_env.add_sync("extra", "foo", "1.0-1", "foo");
    refresh(&failure_env, "available");
    let failed = failure_env.run(&["__preview", "pacman:::foo"]);
    assert_success(&failed);
    assert!(
        stdout(&failed).contains("manager says no"),
        "{}",
        stdout(&failed)
    );
    assert!(stdout(&failed).ends_with('\n'));
}

#[test]
fn apt_installed_gzip_alternates_and_all_actions() {
    let env = TestEnv::new();
    env.pacman_script();
    let apt_get = env.script(
        "apt-get",
        "#!/bin/sh\necho \"apt-get $*\" >> \"$FZPM_TEST_LOG\"\nexit 0\n",
    );
    let apt = env.script(
        "apt",
        r#"#!/bin/sh
echo "apt $*" >> "$FZPM_TEST_LOG"
case "$*" in
  *--upgradable*) printf 'foo/stable 2.0 amd64 [upgradable from: 1.0]\nbar/stable 1.1 amd64\n' ;;
  show*) printf 'Package: foo\nVersion: 2.0\nDescription: foo package\n' ;;
  list*) printf 'Listing...\nfoo/stable 2.0 amd64\nbar/stable 1.1 amd64\ndashed/stable - amd64\nnoslash 1.0 amd64\nWARNING: noise\n' ;;
esac
exit 0
"#,
    );
    let lists = env.dir.path().join("apt-lists");
    fs::create_dir_all(&lists).unwrap();
    let packages = "Package: foo\nVersion: 2.0\nDescription: foo package\nInstalled-Size: 100\nSize: 2048\nDepends: libc6, libfoo\nProvides: foo-alias\nArchitecture: amd64\nMaintainer: Test <test@example.com>\nSection: utils\nPriority: optional\n\nPackage: foo\nVersion: 1.5\nDescription: older foo\nArchitecture: amd64\n\nPackage: bar\nVersion: 1.1\nDescription: bar package\nArchitecture: amd64\n\n";
    fs::write(
        lists.join("deb_debian_dists_trixie_main_binary-amd64_Packages"),
        packages,
    )
    .unwrap();
    // A gzip list and files that must be ignored by the list scanner.
    let gz = lists.join("deb_debian_dists_trixie_contrib_binary-amd64_Packages.gz");
    let mut encoder = flate2::write::GzEncoder::new(
        fs::File::create(&gz).unwrap(),
        flate2::Compression::default(),
    );
    encoder
        .write_all(
            b"Package: foo\nVersion: 2.0\nDescription: contrib foo\nArchitecture: amd64\n\nPackage: baz\nVersion: 3.0\nDescription: baz package\nArchitecture: amd64\n\n",
        )
        .unwrap();
    encoder.finish().unwrap();
    fs::write(lists.join("ignored_Packages.xz"), "not parsed").unwrap();
    fs::write(lists.join("unrelated.txt"), "not parsed").unwrap();

    let status = env.dir.path().join("dpkg-status");
    fs::write(
        &status,
        "Package: bar\nStatus: install ok installed\nVersion: 1.0\nDescription: bar installed\nArchitecture: amd64\n\nPackage: old\nStatus: deinstall ok config-files\nVersion: 0.1\n\n",
    )
    .unwrap();

    let extra = [
        ("FZPM_BACKENDS", "apt"),
        ("FZPM_APT_GET", apt_get.to_str().unwrap()),
        ("FZPM_APT_LIST", apt.to_str().unwrap()),
        ("FZPM_APT_LISTS", lists.to_str().unwrap()),
        ("FZPM_DPKG_STATUS", status.to_str().unwrap()),
    ];

    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &extra,
    );
    assert_success(&refreshed);
    let list = env.run_with_env(&["--no-refresh", "list", "--available", "--json"], &extra);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json.as_array().unwrap().len(), 2, "{json}");
    let foo = json
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "foo")
        .unwrap();
    assert_eq!(foo["status"], "available");
    assert_eq!(foo["version"], "2.0");
    // Both apt list files contain foo 2.0. Files are merged in sorted path
    // order, so the contrib list (which sorts first) supplies the metadata.
    let human = env.run_with_env(&["--no-refresh", "list", "--available"], &extra);
    assert_success(&human);
    assert!(stdout(&human).contains("contrib foo"), "{}", stdout(&human));
    let preview = env.run_with_env(&["__preview", foo["key"].as_str().unwrap()], &extra);
    assert_success(&preview);
    assert!(stdout(&preview).contains("Package: foo"));

    let all = env.run_with_env(&["__preview", "__all__"], &extra);
    assert_success(&all);
    assert!(stdout(&all).contains("apt-get update"), "{}", stdout(&all));
    assert!(
        stdout(&all).contains("apt-get upgrade -y"),
        "{}",
        stdout(&all)
    );
    for absent in ["pacman", "paru", "flatpak", "dnf"] {
        assert!(
            !stdout(&all).contains(absent),
            "the apt ALL card must not advertise {absent}:\n{}",
            stdout(&all)
        );
    }

    let installed = env.run_with_env(
        &["cache", "refresh", "--mode", "installed", "--json"],
        &extra,
    );
    assert_success(&installed);
    let list = env.run_with_env(&["--no-refresh", "list", "--installed", "--json"], &extra);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json.as_array().unwrap().len(), 1, "{json}");
    assert_eq!(json[0]["name"], "bar");
    assert_eq!(json[0]["installed_version"], "1.0");

    let dry = env.run_with_env(
        &["--yes", "--dry-run", "remove", "--no-autoremove", "bar"],
        &extra,
    );
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        text.contains("apt-get remove --no-auto-remove -y -- bar"),
        "--no-autoremove must keep the old removal behavior:\n{text}"
    );

    env.clear_log();
    let remove = env.run_with_env(&["--yes", "remove", "bar"], &extra);
    assert_success(&remove);
    assert!(
        stdout(&remove).contains("Removal complete (1 package)."),
        "{}",
        stdout(&remove)
    );
    assert!(
        env.log_contents()
            .contains("apt-get remove --auto-remove -y -- bar"),
        "{}",
        env.log_contents()
    );

    let updates = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &extra);
    assert_success(&updates);
    let list = env.run_with_env(&["--no-refresh", "list", "--updates", "--json"], &extra);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json.as_array().unwrap().len(), 2, "{json}");

    env.clear_log();
    let all = env.run_with_env(&["--yes", "update", "--all"], &extra);
    assert_success(&all);
    let log = env.log_contents();
    assert!(log.contains("apt-get upgrade -y"), "{log}");
    assert!(
        !log.contains("apt-get upgrade -y --"),
        "update --all must not pass cached package names to apt upgrade: {log}"
    );

    env.clear_log();
    let update = env.run_with_env(&["--yes", "update", "foo"], &extra);
    assert_success(&update);
    assert!(
        env.log_contents()
            .contains("apt-get install -y --only-upgrade -- foo"),
        "{}",
        env.log_contents()
    );
}

#[test]
fn root_metadata_refreshes_run_concurrently_and_replay_in_backend_order() {
    let env = TestEnv::new();
    let apt_get = env.script(
        "apt-get",
        r#"#!/bin/sh
echo "apt-get $*" >> "$FZPM_TEST_LOG"
printf 'apt-get-refresh-output\n'
exit 0
"#,
    );
    let apt = env.script(
        "apt",
        r#"#!/bin/sh
echo "apt $*" >> "$FZPM_TEST_LOG"
exit 0
"#,
    );
    let dnf = env.script(
        "dnf",
        r#"#!/bin/sh
echo "dnf $*" >> "$FZPM_TEST_LOG"
case "$*" in
  *makecache*) printf 'dnf-refresh-output\n' ;;
esac
exit 0
"#,
    );
    env.script(
        "sudo",
        r#"#!/bin/sh
echo "sudo $*" >> "$FZPM_TEST_LOG"
while [ $# -gt 0 ]; do
  case "$1" in
    --) shift; break;;
    *) shift;;
  esac
done
exec "$@"
"#,
    );
    let lists = env.dir.path().join("apt-lists");
    fs::create_dir_all(&lists).unwrap();
    let status = env.dir.path().join("dpkg-status");
    fs::write(&status, "").unwrap();

    let extra = [
        ("FZPM_BACKENDS", "apt,dnf"),
        ("FZPM_APT_GET", apt_get.to_str().unwrap()),
        ("FZPM_APT_LIST", apt.to_str().unwrap()),
        ("FZPM_APT_LISTS", lists.to_str().unwrap()),
        ("FZPM_DPKG_STATUS", status.to_str().unwrap()),
        ("FZPM_DNF_CMD", dnf.to_str().unwrap()),
        ("FZPM_NO_SUDO", ""),
    ];
    let output = env.run_with_env(&["cache", "refresh", "--mode", "available"], &extra);
    assert_success(&output);

    // Both privileged refreshes ran, and their captured output is replayed in
    // backend order (apt before dnf) even though the commands ran concurrently.
    let text = stdout(&output);
    let apt_at = text
        .find("apt-get-refresh-output")
        .unwrap_or_else(|| panic!("apt refresh output missing:\n{text}"));
    let dnf_at = text
        .find("dnf-refresh-output")
        .unwrap_or_else(|| panic!("dnf refresh output missing:\n{text}"));
    assert!(
        apt_at < dnf_at,
        "refresh output must keep backend order:\n{text}"
    );
    let log = env.log_contents();
    assert!(
        log.contains("sudo --") && log.contains("apt-get update"),
        "apt refresh must run through sudo:\n{log}"
    );
    assert!(
        log.contains("dnf makecache --refresh"),
        "dnf refresh must run:\n{log}"
    );
}

#[test]
fn apt_candidate_failure_is_reported() {
    let env = TestEnv::new();
    env.pacman_script();
    let apt_get = env.script("apt-get", "#!/bin/sh\nexit 0\n");
    let apt = env.script("apt", "#!/bin/sh\necho 'apt list exploded' >&2\nexit 9\n");
    let lists = env.dir.path().join("apt-lists");
    fs::create_dir_all(&lists).unwrap();
    let status = env.dir.path().join("dpkg-status");
    fs::write(&status, "").unwrap();
    let extra = [
        ("FZPM_BACKENDS", "apt"),
        ("FZPM_APT_GET", apt_get.to_str().unwrap()),
        ("FZPM_APT_LIST", apt.to_str().unwrap()),
        ("FZPM_APT_LISTS", lists.to_str().unwrap()),
        ("FZPM_DPKG_STATUS", status.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &extra,
    );
    assert_eq!(refreshed.status.code(), Some(1), "{}", stderr(&refreshed));
    assert_eq!(json_array(&refreshed)["total"], 0);
    assert!(
        stderr(&refreshed).contains("apt list exploded"),
        "{}",
        stderr(&refreshed)
    );
}

#[test]
fn dnf_installed_updates_all_and_failures() {
    let env = TestEnv::new();
    let dnf = env.script(
        "dnf",
        r#"#!/bin/sh
echo "dnf $*" >> "$FZPM_TEST_LOG"
case "$*" in
  *"repoquery --installed"*) printf 'foo\t1.0\tFoo\t100\thttps://example.com/foo\tMIT\tx86_64\nbar\t0.5\tBar\t50\thttps://example.com/bar\tMIT\tx86_64\n' ;;
  *"check-update"*) printf 'foo.x86_64\t2.0\trepo-a\n' ;;
  *"repoquery --available"*) printf 'foo\t2.0\tSummary\trepo-a\t100\t200\thttps://example.com/foo\tMIT\tx86_64\nbar\t0.5\tBar\trepo-a\t10\t20\thttps://example.com/bar\tMIT\tx86_64\n' ;;
  info*) printf 'Name : foo\nVersion : 2.0\n' ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "dnf"),
        ("FZPM_DNF_CMD", dnf.to_str().unwrap()),
    ];

    let all_card = env.run_with_env(&["__preview", "__all__"], &envs);
    assert_success(&all_card);
    assert!(
        stdout(&all_card).contains("dnf -y --refresh upgrade"),
        "{}",
        stdout(&all_card)
    );
    assert!(
        !stdout(&all_card).contains("pacman"),
        "{}",
        stdout(&all_card)
    );

    let installed = env.run_with_env(
        &["cache", "refresh", "--mode", "installed", "--json"],
        &envs,
    );
    assert_success(&installed);
    let list = env.run_with_env(&["--no-refresh", "list", "--installed", "--json"], &envs);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json.as_array().unwrap().len(), 2, "{json}");

    let preview = env.run_with_env(&["__preview", json[0]["key"].as_str().unwrap()], &envs);
    assert_success(&preview);
    assert!(
        stdout(&preview).contains("Name : foo"),
        "{}",
        stdout(&preview)
    );

    let dry = env.run_with_env(
        &["--yes", "--dry-run", "remove", "--no-autoremove", "foo"],
        &envs,
    );
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        text.contains("dnf -y --setopt=clean_requirements_on_remove=False remove -- foo"),
        "--no-autoremove must disable dnf's dependency cleanup:\n{text}"
    );

    env.clear_log();
    let remove = env.run_with_env(&["--yes", "remove", "foo"], &envs);
    assert_success(&remove);
    assert!(
        stdout(&remove).contains("Removal complete (1 package)."),
        "{}",
        stdout(&remove)
    );
    assert!(
        env.log_contents().contains("dnf -y remove -- foo"),
        "{}",
        env.log_contents()
    );

    let updates = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &envs);
    assert_success(&updates);
    let list = env.run_with_env(&["--no-refresh", "list", "--updates", "--json"], &envs);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json[0]["status"], "update:1.0", "{json}");

    env.clear_log();
    let all = env.run_with_env(&["--yes", "update", "--all"], &envs);
    assert_success(&all);
    assert!(
        env.log_contents().contains("dnf -y --refresh upgrade"),
        "{}",
        env.log_contents()
    );

    // check-update failure and repoquery failure are surfaced as warnings but
    // still leave a valid (empty) cache.
    let failing = TestEnv::new();
    let dnf_fail = failing.script("dnf", "#!/bin/sh\necho 'dnf exploded' >&2\nexit 7\n");
    let fail_envs = [
        ("FZPM_BACKENDS", "dnf"),
        ("FZPM_DNF_CMD", dnf_fail.to_str().unwrap()),
    ];
    let updates = failing.run_with_env(
        &["cache", "refresh", "--mode", "updates", "--json"],
        &fail_envs,
    );
    assert_eq!(updates.status.code(), Some(1), "{}", stderr(&updates));
    assert_eq!(json_array(&updates)["total"], 0);
    assert!(
        stderr(&updates).contains("check-update failed"),
        "{}",
        stderr(&updates)
    );
    let available = failing.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &fail_envs,
    );
    assert_eq!(available.status.code(), Some(1), "{}", stderr(&available));
    assert_eq!(json_array(&available)["total"], 0);
    assert!(
        stderr(&available).contains("failed"),
        "{}",
        stderr(&available)
    );
}

#[test]
fn aur_updates_actions_fallback_and_failures() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.script(
        "paru",
        r#"#!/bin/sh
echo "paru $*" >> "$FZPM_TEST_LOG"
case "$1" in
  -Sl) printf 'aur foo 1.0\naur bar unknown-version\nextra skipped 2.0\nmalformed\n' ;;
  -Qua) printf 'foo 0.9 -> 1.0\n' ;;
  -Siia) printf 'Name : foo\nVersion : 1.0\n' ;;
esac
exit 0
"#,
    );
    env.add_sync("extra", "foo", "1.0-1", "repo foo");
    env.add_installed("foo", "0.9", "installed foo");
    env.add_installed("bar", "0.5", "installed bar");
    refresh(&env, "available");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&refreshed);
    let list = env.run_with_env(&["--no-refresh", "list", "--available", "--json"], &both);
    assert_success(&list);
    let json = json_array(&list);
    let grouped = by_name(&json);
    assert_eq!(grouped.get("foo").map(|v| v.len()), Some(2), "{json}");
    let bar = grouped.get("bar").unwrap();
    assert_eq!(
        bar[0]["version"], "0.5",
        "unknown AUR versions fall back to installed: {json}"
    );
    assert_eq!(bar[0]["status"], "installed");

    let updates = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &both);
    assert_success(&updates);
    let list = env.run_with_env(&["--no-refresh", "list", "--updates", "--json"], &both);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json[0]["status"], "update:0.9", "{json}");

    env.clear_log();
    let all = env.run_with_env(&["--yes", "update", "--all"], &both);
    assert_success(&all);
    assert!(
        env.log_contents()
            .contains("paru -Syu --sudoloop --noconfirm"),
        "{}",
        env.log_contents()
    );
    assert!(
        !env.log_contents().contains("pacman -Syu"),
        "the AUR helper covers repos too: {}",
        env.log_contents()
    );

    for mode in ["installed", "available"] {
        let refreshed = env.run_with_env(&["cache", "refresh", "--mode", mode, "--json"], &both);
        assert_success(&refreshed);
    }
    let dry = env.run_with_env(
        &["--yes", "--dry-run", "remove", "--no-autoremove", "aur:foo"],
        &both,
    );
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        text.contains("paru -R --sudoloop --noconfirm -- foo") && !text.contains("paru -Rs"),
        "--no-autoremove must keep the old removal behavior:\n{text}"
    );

    env.clear_log();
    let remove = env.run_with_env(&["--yes", "remove", "aur:foo"], &both);
    assert_success(&remove);
    assert!(
        env.log_contents()
            .contains("paru -Rs --sudoloop --noconfirm -- foo"),
        "{}",
        env.log_contents()
    );

    // Fallback to paru's own name cache when `-Sl aur` is unsupported.
    let fallback = TestEnv::new();
    fallback.pacman_script();
    let broken = fallback.script("paru-broken", "#!/bin/sh\nexit 1\n");
    let home = fallback.dir.path().join("home");
    fs::create_dir_all(home.join(".cache/paru")).unwrap();
    fs::write(
        home.join(".cache/paru/packages.aur"),
        "from-cache\nanother\n",
    )
    .unwrap();
    let fallback_env = [
        ("FZPM_BACKENDS", "aur"),
        ("FZPM_AUR_HELPER", broken.to_str().unwrap()),
        ("HOME", home.to_str().unwrap()),
    ];
    let refreshed = fallback.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &fallback_env,
    );
    assert_success(&refreshed);
    assert_eq!(
        json_array(&refreshed)["metadata_stale"]["available"],
        true,
        "the local AUR name cache is not a live metadata refresh: {}",
        stdout(&refreshed)
    );
    assert!(
        stderr(&refreshed).contains("metadata that was not refreshed"),
        "the fallback must be visible to the user:\n{}",
        stderr(&refreshed)
    );
    let info = fallback.run_with_env(&["cache", "info", "--json"], &fallback_env);
    assert_success(&info);
    let json = json_array(&info);
    let available = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "available")
        .expect("available cache info");
    assert!(
        available["backends"]
            .as_array()
            .unwrap()
            .iter()
            .any(|stat| stat["backend"] == "aur"
                && stat["note"]
                    .as_str()
                    .is_some_and(|note| note.contains("cached paru package list"))),
        "the AUR fallback reason must be recorded: {available}"
    );
    let list = fallback.run_with_env(
        &["--no-refresh", "list", "--available", "--json"],
        &fallback_env,
    );
    assert_success(&list);
    let names: Vec<String> = json_array(&list)
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, vec!["another", "from-cache"]);

    // No fallback cache and a failing helper: the refresh reports an error.
    let no_cache = TestEnv::new();
    let broken = no_cache.script("paru-broken", "#!/bin/sh\necho nope >&2\nexit 2\n");
    let refreshed = no_cache.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &[
            ("FZPM_BACKENDS", "aur"),
            ("FZPM_AUR_HELPER", broken.to_str().unwrap()),
            ("HOME", no_cache.dir.path().to_str().unwrap()),
        ],
    );
    assert_eq!(refreshed.status.code(), Some(1), "{}", stderr(&refreshed));
    assert_eq!(json_array(&refreshed)["total"], 0);
    assert!(
        stderr(&refreshed).contains("failed"),
        "{}",
        stderr(&refreshed)
    );

    // `-Qua` with exit 1 and no stdout means "nothing to update".
    let empty = TestEnv::new();
    empty.pacman_script();
    let helper = empty.script("paru", "#!/bin/sh\nexit 1\n");
    let refreshed = empty.run_with_env(
        &["cache", "refresh", "--mode", "updates", "--json"],
        &[
            ("FZPM_BACKENDS", "aur"),
            ("FZPM_AUR_HELPER", helper.to_str().unwrap()),
        ],
    );
    assert_success(&refreshed);
    assert_eq!(json_array(&refreshed)["total"], 0);
}

#[test]
fn aur_fallback_and_failed_update_check_are_not_current() {
    // A failed live AUR listing may fall back to paru's local name cache, but
    // an empty fallback is not a current "no packages" answer.
    let fallback = TestEnv::new();
    fallback.pacman_script();
    let broken = fallback.script("paru-broken", "#!/bin/sh\necho nope >&2\nexit 2\n");
    let home = fallback.dir.path().join("home");
    fs::create_dir_all(home.join(".cache/paru")).unwrap();
    fs::write(home.join(".cache/paru/packages.aur"), "").unwrap();
    let fallback_envs = [
        ("FZPM_BACKENDS", "aur"),
        ("FZPM_AUR_HELPER", broken.to_str().unwrap()),
        ("HOME", home.to_str().unwrap()),
    ];
    let refreshed = fallback.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &fallback_envs,
    );
    assert_success(&refreshed);
    assert_eq!(
        json_array(&refreshed)["metadata_stale"]["available"],
        true,
        "{}",
        stdout(&refreshed)
    );
    let install = fallback.run_with_env(&["install"], &fallback_envs);
    assert_ne!(
        install.status.code(),
        Some(0),
        "an empty local-cache fallback must not look like a current empty listing; stdout:\n{}\nstderr:\n{}",
        stdout(&install),
        stderr(&install)
    );
    assert!(
        !stdout(&install).contains("no packages were found"),
        "the empty fallback must not blame the package manager configuration:\n{}",
        stdout(&install)
    );
    assert!(
        stderr(&install).contains("metadata"),
        "the error must explain that the AUR metadata was not refreshed:\n{}",
        stderr(&install)
    );

    // Only exit status 1 with empty stdout means "no AUR updates". Any other
    // failure must stay an error instead of becoming a fresh empty statistic.
    let updates = TestEnv::new();
    updates.pacman_script();
    let helper = updates.script("paru", "#!/bin/sh\necho 'aur offline' >&2\nexit 3\n");
    let update_envs = [
        ("FZPM_BACKENDS", "aur"),
        ("FZPM_AUR_HELPER", helper.to_str().unwrap()),
    ];
    let refreshed = updates.run_with_env(
        &["cache", "refresh", "--mode", "updates", "--json"],
        &update_envs,
    );
    assert_eq!(refreshed.status.code(), Some(1), "{}", stderr(&refreshed));
    assert_eq!(
        json_array(&refreshed)["stale"]["updates"],
        true,
        "a helper failure must leave the update cache stale: {}",
        stdout(&refreshed)
    );
    assert!(
        stderr(&refreshed).contains("aur offline"),
        "the helper's error must not be discarded:\n{}",
        stderr(&refreshed)
    );
    let update = updates.run_with_env(&["update"], &update_envs);
    assert_ne!(
        update.status.code(),
        Some(0),
        "a failed AUR update check must not become a current empty view; stdout:\n{}\nstderr:\n{}",
        stdout(&update),
        stderr(&update)
    );
    assert!(
        !stdout(&update).contains("No updates available."),
        "a failed AUR update check must not claim there are no updates:\n{}",
        stdout(&update)
    );

    // Status 1 is only "nothing to update" when the helper stayed silent. An
    // error on stderr still has to fail instead of becoming a fresh empty view.
    let noisy = TestEnv::new();
    noisy.pacman_script();
    let helper = noisy.script(
        "paru",
        "#!/bin/sh\necho 'error: failed to sync AUR database' >&2\nexit 1\n",
    );
    let noisy_envs = [
        ("FZPM_BACKENDS", "aur"),
        ("FZPM_AUR_HELPER", helper.to_str().unwrap()),
    ];
    let refreshed = noisy.run_with_env(
        &["cache", "refresh", "--mode", "updates", "--json"],
        &noisy_envs,
    );
    assert_eq!(refreshed.status.code(), Some(1), "{}", stderr(&refreshed));
    assert_eq!(
        json_array(&refreshed)["stale"]["updates"],
        true,
        "a status-1 helper error must leave the update cache stale: {}",
        stdout(&refreshed)
    );
    assert!(
        stderr(&refreshed).contains("failed to sync AUR database"),
        "the helper's stderr must be surfaced:\n{}",
        stderr(&refreshed)
    );
    let update = noisy.run_with_env(&["--no-refresh", "update", "--json"], &noisy_envs);
    assert_ne!(
        update.status.code(),
        Some(0),
        "a status-1 helper error must not become a current empty view; stdout:\n{}\nstderr:\n{}",
        stdout(&update),
        stderr(&update)
    );
    assert!(
        !stdout(&update).contains("No updates available."),
        "a status-1 helper error must not claim there are no updates:\n{}",
        stdout(&update)
    );
}

#[test]
fn legacy_metadata_stale_note_survives_preservation_and_picker_refresh() {
    let env = TestEnv::new();
    env.pacman_script();
    env.checkupdates_script("2");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");
    let dnf = env.script("dnf-legacy", "#!/bin/sh\nexit 0\n");
    let envs = [
        ("FZPM_BACKENDS", "pacman,dnf"),
        ("FZPM_DNF_CMD", dnf.to_str().unwrap()),
        ("FZPM_NO_SUDO", "1"),
    ];

    // A snapshot from a build before the metadata_stale field existed can
    // carry the evidence only in the note; migration must keep it when the
    // rows are preserved.
    let updates_dir = env.cache.join("v11/updates");
    fs::create_dir_all(updates_dir.join("records")).unwrap();
    fs::write(updates_dir.join("index.tsv"), "").unwrap();
    let legacy = serde_json::json!({
        "version": 11,
        "mode": "updates",
        "updated_at": 1,
        "count": 0,
        "generation": "",
        "backends": [
            {
                "backend": "pacman",
                "count": 0,
                "duration_ms": 0,
                "error": null,
                "note": "no updates (fresh via checkupdates)",
                "preserved": false,
                "metadata_stale": false
            },
            {
                "backend": "dnf",
                "count": 0,
                "duration_ms": 0,
                "error": null,
                "note": "metadata not refreshed (needs sudo or failed)",
                "preserved": false
            }
        ]
    });
    fs::write(
        updates_dir.join("meta.json"),
        serde_json::to_vec(&legacy).unwrap(),
    )
    .unwrap();

    // A filtered pacman refresh must preserve the legacy dnf evidence.
    let filtered = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "cache",
            "refresh",
            "--mode",
            "updates",
            "--json",
        ],
        &envs,
    );
    assert_success(&filtered);
    let info = env.run_with_env(&["cache", "info", "--json"], &envs);
    assert_success(&info);
    let json = json_array(&info);
    let updates = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "updates")
        .expect("updates cache info");
    let dnf_stat = updates["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stat| stat["backend"] == "dnf")
        .expect("preserved dnf statistic");
    assert_eq!(
        dnf_stat["metadata_stale"], true,
        "preserving a legacy note must keep its stale meaning: {updates}"
    );
    assert!(
        dnf_stat["note"]
            .as_str()
            .is_some_and(|note| note.contains("metadata not refreshed")),
        "the legacy note must not be replaced by a neutral preserved note: {updates}"
    );

    // The picker refresh must keep that evidence even though dnf now lists
    // successfully, because this process still cannot refresh its privileged
    // metadata.
    let meta_path = updates_dir.join("meta.json");
    let mut meta: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&meta_path).unwrap()).unwrap();
    meta["updated_at"] = serde_json::json!(1);
    fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
    let fzf = fake_fzf(&env, "#!/bin/sh\ncat >/dev/null\nsleep 1.5\nexit 1\n");
    let picker = env.run_with_env(
        &["--backend", "pacman,dnf", "update"],
        &[
            ("FZPM_DNF_CMD", dnf.to_str().unwrap()),
            ("FZPM_NO_SUDO", "1"),
            ("FZPM_FZF_CMD", fzf.to_str().unwrap()),
        ],
    );
    assert_eq!(picker.status.code(), Some(130), "{}", stderr(&picker));
    let info = env.run_with_env(&["cache", "info", "--json"], &envs);
    assert_success(&info);
    let json = json_array(&info);
    let updates = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "updates")
        .expect("updates cache info after picker");
    let dnf_stat = updates["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stat| stat["backend"] == "dnf")
        .expect("dnf statistic after picker");
    assert_eq!(
        dnf_stat["metadata_stale"], true,
        "the picker refresh lost the legacy stale evidence: {updates}"
    );
    assert!(
        updates["updated_at"].as_i64().unwrap_or(0) > 1,
        "the picker did not write the cache: {updates}"
    );

    // An empty dnf update view must not be reported as a current empty result.
    let empty = env.run_with_env(
        &[
            "--backend",
            "dnf",
            "--no-refresh",
            "list",
            "--updates",
            "--json",
        ],
        &envs,
    );
    assert_eq!(
        empty.status.code(),
        Some(2),
        "stdout:\n{}\nstderr:\n{}",
        stdout(&empty),
        stderr(&empty)
    );
    assert!(
        stderr(&empty).contains("metadata"),
        "the error must explain the unrefreshed metadata:\n{}",
        stderr(&empty)
    );
}

#[test]
fn old_cache_version_is_not_trusted_without_refresh() {
    let env = TestEnv::new();
    env.pacman_script();

    // v8 is an older cache format. Its failed-refresh evidence may exist
    // only in notes the current model cannot always interpret, so an empty v8
    // snapshot must not answer a current invocation.
    let old = env.cache.join("v8/updates");
    fs::create_dir_all(old.join("records")).unwrap();
    fs::write(old.join("index.tsv"), "").unwrap();
    let meta = serde_json::json!({
        "version": 8,
        "mode": "updates",
        "updated_at": 1,
        "count": 0,
        "generation": "",
        "backends": [{
            "backend": "pacman",
            "count": 0,
            "duration_ms": 0,
            "error": null,
            "note": "checkupdates failed: network down; using the local sync databases",
            "preserved": false,
            "metadata_stale": false
        }]
    });
    fs::write(old.join("meta.json"), serde_json::to_vec(&meta).unwrap()).unwrap();

    let output = env.run(&["--no-refresh", "--json", "update"]);
    assert_ne!(
        output.status.code(),
        Some(0),
        "an old-version cache must not become a current empty view; stdout:\n{}\nstderr:\n{}",
        stdout(&output),
        stderr(&output)
    );
    assert!(
        !stdout(&output).contains("No updates available."),
        "an old-version cache must be rebuilt instead of trusted:\n{}",
        stdout(&output)
    );
}

#[test]
fn flatpak_user_scope_updates_and_empty_metadata() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak",
        r#"#!/bin/sh
echo "flatpak $*" >> "$FZPM_TEST_LOG"
case "$1" in
  remote-ls)
    case " $* " in
      *" --updates "*) printf 'org.example.App\t\t\tflathub\tstable\tx86_64\n' ;;
      *) printf 'org.example.App\t\t\tflathub\tstable\tx86_64\norg.example.App\tExample\t1.0\tvendor\tstable\tx86_64\norg.empty\t\t\tflathub\tstable\tx86_64\n' ;;
    esac
    ;;
  list)
    case " $* " in
      *" --app "*) printf 'org.example.App\tExample\t\tflathub\tuser\tstable\tx86_64\n' ;;
      *" --columns=installation "*) printf 'user\n' ;;
      *) printf 'org.example.App\tExample\t\tflathub\tuser\tstable\tx86_64\n' ;;
    esac
    ;;
  search) printf 'org.example.App\tExample\t1.0\tstable\tflathub\n' ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];

    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &envs,
    );
    assert_success(&refreshed);
    let all_card = env.run_with_env(&["__preview", "__all__"], &envs);
    assert_success(&all_card);
    assert!(
        stdout(&all_card).contains("update -y --noninteractive --user"),
        "the card must show the scope the plan will use:\n{}",
        stdout(&all_card)
    );
    assert!(
        !stdout(&all_card).contains("pacman"),
        "the flatpak ALL card must not advertise pacman:\n{}",
        stdout(&all_card)
    );

    // A detected flatpak with no installed applications produces no plan, so
    // the card must not advertise an update command either.
    let empty_flatpak = env.script(
        "flatpak-empty",
        "#!/bin/sh\ncase \"$1\" in list|remote-ls) exit 0 ;; esac\nexit 0\n",
    );
    let empty_card = env.run_with_env(
        &["__preview", "__all__"],
        &[
            ("FZPM_BACKENDS", "flatpak"),
            ("FZPM_FLATPAK_CMD", empty_flatpak.to_str().unwrap()),
        ],
    );
    assert_success(&empty_card);
    assert!(
        stdout(&empty_card).contains("No upgrade commands are needed"),
        "{}",
        stdout(&empty_card)
    );
    assert!(
        !stdout(&empty_card).contains("flatpak update"),
        "{}",
        stdout(&empty_card)
    );

    let list = env.run_with_env(&["--no-refresh", "list", "--available", "--json"], &envs);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(
        json.as_array().unwrap().len(),
        2,
        "app IDs are deduplicated: {json}"
    );
    let human = env.run_with_env(&["--no-refresh", "list", "--available"], &envs);
    assert_success(&human);
    assert!(
        stdout(&human).contains("Flatpak application"),
        "{}",
        stdout(&human)
    );

    let installed = env.run_with_env(
        &["cache", "refresh", "--mode", "installed", "--json"],
        &envs,
    );
    assert_success(&installed);
    let list = env.run_with_env(&["--no-refresh", "list", "--installed", "--json"], &envs);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json[0]["scope"], "user", "{json}");

    let dry = env.run_with_env(
        &[
            "--yes",
            "--dry-run",
            "remove",
            "--no-autoremove",
            "flatpak:org.example.App",
        ],
        &envs,
    );
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        text.contains("flatpak uninstall -y --noninteractive --user org.example.App")
            && !text.contains("--unused"),
        "--no-autoremove must not schedule runtime cleanup:\n{text}"
    );

    env.clear_log();
    let remove = env.run_with_env(&["--yes", "remove", "flatpak:org.example.App"], &envs);
    assert_success(&remove);
    assert!(
        stdout(&remove).contains("Removal complete (1 package)."),
        "{}",
        stdout(&remove)
    );
    let log = env.log_contents();
    assert!(
        log.contains("flatpak uninstall -y --noninteractive --user org.example.App"),
        "{log}"
    );
    assert!(
        log.contains("flatpak uninstall -y --noninteractive --user --unused"),
        "remove must clean up unused runtimes by default:\n{log}"
    );

    // A full ref may be installed with no pending update. Rebuild installed
    // evidence after the removal action so the update decision is not based on
    // a generation-stale snapshot.
    let installed = env.run_with_env(
        &["cache", "refresh", "--mode", "installed", "--json"],
        &envs,
    );
    assert_success(&installed);
    env.clear_log();
    let installed_ref = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "update",
            "flatpak:org.example.App/x86_64/stable",
        ],
        &envs,
    );
    assert_success(&installed_ref);
    assert!(
        stdout(&installed_ref).contains("--user org.example.App/x86_64/stable"),
        "{}",
        stdout(&installed_ref)
    );

    let updates = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &envs);
    assert_success(&updates);
    let list = env.run_with_env(&["--no-refresh", "list", "--updates", "--json"], &envs);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json[0]["status"], "update:stable", "{json}");

    env.clear_log();
    let all = env.run_with_env(&["--yes", "update", "--all"], &envs);
    assert_success(&all);
    assert!(
        env.log_contents()
            .contains("flatpak update -y --noninteractive --user"),
        "{}",
        env.log_contents()
    );

    // A full upgrade must still run even when there is no cached update list:
    // flatpak reports which installations exist instead of relying on rows.
    let cleared = env.run(&["cache", "clear"]);
    assert_success(&cleared);
    env.clear_log();
    let all_without_cache = env.run_with_env(&["--yes", "update", "--all"], &envs);
    assert_success(&all_without_cache);
    assert!(
        env.log_contents()
            .contains("flatpak update -y --noninteractive --user"),
        "full upgrade skipped flatpak without a cache:\n{}",
        env.log_contents()
    );
}

#[test]
fn flatpak_cleanup_failure_does_not_block_other_selected_removals() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak-cleanup-order",
        r#"#!/bin/sh
echo "flatpak $*" >> "$FZPM_TEST_LOG"
case "$1" in
  list)
    case " $* " in
      *" --app --json "*) exit 0 ;;
      *" --app "*) printf 'org.example.System\tSystem\t1.0\tflathub\tsystem\tstable\tx86_64\norg.example.User\tUser\t1.0\tflathub\tuser\tstable\tx86_64\n' ;;
      *" --columns=installation "*) printf 'system\nuser\n' ;;
    esac
    ;;
esac
case " $* " in
  *" --unused "*)
    case " $* " in
      *" --system "*)
        echo "system cleanup failed" >&2
        exit 7
        ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let installed = env.run_with_env(
        &["cache", "refresh", "--mode", "installed", "--json"],
        &envs,
    );
    assert_success(&installed);

    env.clear_log();
    let remove = env.run_with_env(
        &[
            "--yes",
            "remove",
            "flatpak:org.example.System",
            "flatpak:org.example.User",
        ],
        &envs,
    );
    assert_eq!(
        remove.status.code(),
        Some(1),
        "the failing cleanup must still fail the action:\n{}",
        stderr(&remove)
    );
    let log = env.log_contents();
    let system_uninstall = log
        .find("uninstall -y --noninteractive --system org.example.System/x86_64/stable")
        .expect("system application uninstall");
    let user_uninstall = log
        .find("uninstall -y --noninteractive --user org.example.User/x86_64/stable")
        .expect("user application uninstall");
    let system_cleanup = log
        .find("uninstall -y --noninteractive --system --unused")
        .expect("system runtime cleanup");
    assert!(
        system_uninstall < system_cleanup && user_uninstall < system_cleanup,
        "a cleanup failure must not leave another selected application installed:\n{log}"
    );
}

#[test]
fn flatpak_named_installation_uses_the_installation_flag() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak-named",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --columns=installation "*) printf 'system\nsystem (custom)\n' ;;
      *) printf 'org.example.App\tExample\t1.0\tflathub\tsystem (custom)\tstable\tx86_64\n' ;;
    esac
    ;;
  remote-ls)
    case " $* " in
      *" --updates "*) printf 'org.example.App\tExample\t2.0\tflathub\tstable\tx86_64\n' ;;
      *) printf 'org.example.App\tExample\t2.0\tflathub\tstable\tx86_64\n' ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &envs);
    assert_success(&refreshed);

    let card = env.run_with_env(&["__preview", "__all__"], &envs);
    assert_success(&card);
    let card_text = stdout(&card);
    assert!(
        card_text.contains("--installation=custom"),
        "the ALL card must address the named installation by its id:\n{card_text}"
    );
    assert!(
        card_text.contains("--system"),
        "the default system installation must not be skipped when a named one is present:\n{card_text}"
    );
    assert!(
        !card_text.contains("--installation=system (custom)"),
        "the Flatpak display name must not be passed as the installation id:\n{card_text}"
    );

    let dry = env.run_with_env(&["--yes", "--dry-run", "update", "--all"], &envs);
    assert_success(&dry);
    let dry_text = stdout(&dry);
    assert!(
        dry_text.contains("--installation=custom"),
        "the action must address the named installation by its id:\n{dry_text}"
    );
    assert!(
        dry_text.contains("--system"),
        "the action must include the default system installation too:\n{dry_text}"
    );

    // Selective updates use the cached package scope, which also carries the
    // display string rather than the installation id.
    let selective = env.run_with_env(&["--yes", "--dry-run", "update", "org.example.App"], &envs);
    assert_success(&selective);
    let selective_text = stdout(&selective);
    assert!(
        selective_text.contains("--installation=custom"),
        "a selective update must use the installation id:\n{selective_text}"
    );
    assert!(
        !selective_text.contains("--installation=system (custom)"),
        "a selective update must not pass the display name:\n{selective_text}"
    );

    // A named installation is a non-default system-wide installation, so the
    // plan needs root just like the default system scope.
    let sudo_envs = [envs[0], envs[1], ("FZPM_NO_SUDO", "")];
    let sudo_dry = env.run_with_env(&["--yes", "--dry-run", "update", "--all"], &sudo_envs);
    assert_success(&sudo_dry);
    let sudo_text = stdout(&sudo_dry);
    assert!(
        sudo_text.contains("sudo --") && sudo_text.contains("--installation=custom"),
        "a named system-wide installation must use the sudo wrapper:\n{sudo_text}"
    );
}

#[test]
fn flatpak_enumeration_failure_is_reported_for_a_full_upgrade() {
    let env = TestEnv::new();
    let broken = env.script(
        "flatpak-broken",
        "#!/bin/sh\necho 'flatpak listing failed' >&2\nexit 3\n",
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", broken.to_str().unwrap()),
    ];

    let card = env.run_with_env(&["__preview", "__all__"], &envs);
    assert_success(&card);
    assert!(
        stdout(&card).contains("Could not build the upgrade plan"),
        "{}",
        stdout(&card)
    );
    assert!(
        !stdout(&card).contains("No upgrade commands are needed"),
        "{}",
        stdout(&card)
    );

    let dry = env.run_with_env(&["--yes", "--dry-run", "update", "--all"], &envs);
    assert_eq!(dry.status.code(), Some(1), "{}", stderr(&dry));
    assert!(
        stderr(&dry).contains("flatpak"),
        "the action must report the failed backend:\n{}",
        stderr(&dry)
    );
}

#[test]
fn flatpak_scope_enumeration_failure_is_not_hidden_by_cached_rows() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak-scope-fail",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --columns=installation "*)
        echo "scope listing failed" >&2
        exit 3
        ;;
      *) printf 'org.example.App\tExample\t1.0\tflathub\tuser\tstable\tx86_64\n' ;;
    esac
    ;;
  remote-ls)
    case " $* " in
      *" --updates "*) printf 'org.example.App\tExample\t2.0\tflathub\tstable\tx86_64\n' ;;
      *) printf 'org.example.App\tExample\t2.0\tflathub\tstable\tx86_64\n' ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &envs);
    assert_success(&refreshed);

    // The cache has a user-scope row, but the live scope enumeration failed.
    // Falling back to cached scopes would silently skip runtime-only or newly
    // added installations, so the full upgrade must report the failure.
    let dry = env.run_with_env(&["--yes", "--dry-run", "update", "--all"], &envs);
    assert_eq!(dry.status.code(), Some(1), "{}", stderr(&dry));
    assert!(
        stderr(&dry).contains("scope listing failed"),
        "the action must report the failed scope enumeration:\n{}",
        stderr(&dry)
    );

    let card = env.run_with_env(&["__preview", "__all__"], &envs);
    assert_success(&card);
    assert!(
        stdout(&card).contains("Could not build the upgrade plan"),
        "the card must not claim a complete plan after enumeration failed:\n{}",
        stdout(&card)
    );
}

#[test]
fn update_picker_does_not_wait_for_flatpak_scope_enumeration() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak-lazy",
        r#"#!/bin/sh
case "$1" in
  list) printf 'org.example.App\tExample\t1.0\tflathub\tuser\tstable\tx86_64\n' ;;
  remote-ls) printf 'org.example.App\tExample\t2.0\tflathub\tstable\tx86_64\n' ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &envs);
    assert_success(&refreshed);

    // Opening the update picker must not enumerate flatpak scopes before fzf
    // starts; the ALL card is built lazily when its preview is requested.
    let marker = env.dir.path().join("scope-enumeration-started");
    env.script(
        "flatpak-lazy",
        &format!(
            "#!/bin/sh\necho started > '{}'\nsleep 5\nexit 0\n",
            marker.display()
        ),
    );
    let fzf = env.script("quick-fzf", "#!/bin/sh\ncat >/dev/null\nexit 130\n");
    let started = std::time::Instant::now();
    let output = env.run_with_env(
        &["--no-refresh", "update"],
        &[
            ("FZPM_BACKENDS", "flatpak"),
            ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
            ("FZPM_FZF_CMD", fzf.to_str().unwrap()),
        ],
    );
    let elapsed = started.elapsed();
    assert_eq!(output.status.code(), Some(130), "{}", stderr(&output));
    assert!(
        elapsed < std::time::Duration::from_secs(4),
        "the update picker waited {elapsed:?} before closing fzf"
    );
    assert!(
        !marker.exists(),
        "the update picker ran flatpak scope enumeration before launching fzf"
    );
}

#[test]
fn full_flatpak_upgrade_includes_a_scope_with_only_runtimes() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak-runtime",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --columns=installation "*) printf 'system\nuser\n' ;;
      *) printf 'org.example.System\tSystem\t1.0\tflathub\tsystem\tstable\tx86_64\n' ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];

    // The user scope has runtimes but no applications. A full update must
    // still cover it because `flatpak update` updates runtimes too.
    let card = env.run_with_env(&["__preview", "__all__"], &envs);
    assert_success(&card);
    let card_text = stdout(&card);
    for scope in ["--system", "--user"] {
        assert!(
            card_text.contains(&format!("update -y --noninteractive {scope}")),
            "the card must include the runtime-only scope ({scope}):\n{card_text}"
        );
    }

    let dry = env.run_with_env(&["--yes", "--dry-run", "update", "--all"], &envs);
    assert_success(&dry);
    let dry_text = stdout(&dry);
    for scope in ["--system", "--user"] {
        assert!(
            dry_text.contains(&format!(
                "flatpak-runtime update -y --noninteractive {scope}"
            )),
            "the action must include the runtime-only scope ({scope}):\n{dry_text}"
        );
    }
}

#[test]
fn flatpak_full_listing_fallback_keeps_runtime_only_scopes() {
    let env = TestEnv::new();
    // The compatibility response ignores --columns and returns full rows.
    // The runtime-only user installation must still contribute a scope.
    let flatpak = env.script(
        "flatpak-full-fallback",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --app "*)
        printf 'org.example.System\tSystem\t1.0\tflathub\tsystem\tstable\tx86_64\n'
        ;;
      *" --columns=installation "*)
        # The compatibility response ignores --columns and emits full rows.
        # The runtime-only user installation must still contribute a scope.
        printf 'System\torg.example.System\t1.0\tstable\tflathub\tsystem\n'
        printf 'Platform\torg.freedesktop.Platform\t1.0\tstable\tflathub\tuser\n'
        ;;
      *" --json "*)
        printf '[{"name":"System","application_id":"org.example.System","branch":"stable","arch":"x86_64","origin":"flathub","installation":"system"},{"name":"Platform","application_id":"org.freedesktop.Platform","branch":"stable","arch":"x86_64","origin":"flathub","installation":"user"}]\n'
        ;;
      *)
        printf 'System\torg.example.System\t1.0\tstable\tflathub\tsystem\n'
        printf 'Platform\torg.freedesktop.Platform\t1.0\tstable\tflathub\tuser\n'
        ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];

    let card = env.run_with_env(&["__preview", "__all__"], &envs);
    assert_success(&card);
    let card_text = stdout(&card);
    for scope in ["--system", "--user"] {
        assert!(
            card_text.contains(&format!("update -y --noninteractive {scope}")),
            "the fallback must keep the runtime-only scope ({scope}):\n{card_text}"
        );
    }

    let dry = env.run_with_env(&["--yes", "--dry-run", "update", "--all"], &envs);
    assert_success(&dry);
    let dry_text = stdout(&dry);
    for scope in ["--system", "--user"] {
        assert!(
            dry_text.contains(&format!(
                "flatpak-full-fallback update -y --noninteractive {scope}"
            )),
            "the action must keep the runtime-only scope ({scope}):\n{dry_text}"
        );
    }
}

#[test]
fn flatpak_unscoped_json_without_installation_is_not_guessed() {
    let env = TestEnv::new();
    // An older compatibility response ignores --columns and emits a scoped
    // listing. Its JSON omits the installation field, so the planner cannot
    // prove that a named installation is not being skipped and must refuse to
    // build a full-upgrade plan instead of guessing --user/--system.
    let flatpak = env.script(
        "flatpak-scoped-json",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --columns=installation "*)
        printf 'Platform\torg.freedesktop.Platform\t1.0\tstable\tflathub\n'
        ;;
      *" --json "*)
        printf '[{"name":"Platform","application_id":"org.freedesktop.Platform","branch":"stable"}]\n'
        ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];

    let card = env.run_with_env(&["__preview", "__all__"], &envs);
    assert_success(&card);
    let card_text = stdout(&card);
    assert!(
        card_text.contains("Could not build the upgrade plan")
            && card_text.contains("cannot determine every installed scope"),
        "the card must refuse to narrow the plan:\n{card_text}"
    );
    assert!(
        !card_text.contains("--user") && !card_text.contains("--system"),
        "the card must not guess a user or system scope:\n{card_text}"
    );

    let dry = env.run_with_env(&["--yes", "--dry-run", "update", "--all"], &envs);
    assert_eq!(dry.status.code(), Some(1), "{}", stderr(&dry));
    assert!(
        stderr(&dry).contains("cannot determine every installed scope"),
        "the action must fail instead of narrowing the plan:\n{}",
        stderr(&dry)
    );
}

#[test]
fn preview_all_updates_every_installed_flatpak_scope() {
    let env = TestEnv::new();
    // The packaged Flatpak uses an internal wrapper as FZPM_FLATPAK_CMD. The
    // card must show the executable the action will actually use instead of
    // substituting a more familiar name.
    let flatpak = env.script(
        "flatpak-host",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --columns=installation "*) printf 'system\nuser\n' ;;
      *) printf 'org.example.System\tSystem\t1.0\tflathub\tsystem\tstable\tx86_64\norg.example.User\tUser\t1.0\tflathub\tuser\tstable\tx86_64\n' ;;
    esac
    ;;
  remote-ls)
    case " $* " in
      *" --updates "*) printf 'org.example.User\tUser\t2.0\tflathub\tstable\tx86_64\n' ;;
      *) printf 'org.example.User\tUser\t2.0\tflathub\tstable\tx86_64\n' ;;
    esac
    ;;
  info) printf 'Name : Example\n' ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &envs);
    assert_success(&refreshed);

    // The update cache only has a user-scope row. A full upgrade must still
    // cover every installed scope rather than inheriting that narrow view.
    let card = env.run_with_env(&["__preview", "__all__"], &envs);
    assert_success(&card);
    let card_text = stdout(&card);
    for scope in ["--user", "--system"] {
        assert!(
            card_text.contains(&format!("flatpak-host update -y --noninteractive {scope}")),
            "the card must update every installed scope ({scope}):\n{card_text}"
        );
    }
    assert!(
        card_text.contains("flatpak-host"),
        "the card must show the executable the action will use:\n{card_text}"
    );

    let dry = env.run_with_env(&["--yes", "--dry-run", "update", "--all"], &envs);
    assert_success(&dry);
    let dry_text = stdout(&dry);
    for scope in ["--user", "--system"] {
        assert!(
            dry_text.contains(&format!("flatpak-host update -y --noninteractive {scope}")),
            "the action must update every installed scope ({scope}):\n{dry_text}"
        );
    }
}

#[cfg(target_os = "linux")]
struct SignalPickerFiles {
    slow: std::path::PathBuf,
    slow_pid: std::path::PathBuf,
    fzf: std::path::PathBuf,
    fzf_pid: std::path::PathBuf,
    session_copy: std::path::PathBuf,
    fzf_marker: std::path::PathBuf,
}

#[cfg(target_os = "linux")]
fn signal_picker_files(env: &TestEnv) -> SignalPickerFiles {
    env.pacman_script();
    let slow_pid = env.dir.path().join("signal-paru.pid");
    let slow = env.script(
        "paru",
        &format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n",
            slow_pid.display()
        ),
    );
    env.add_sync("extra", "foo", "1.0-1", "foo");

    // Prime only with pacman so the picker still starts a cancellable refresh
    // for the AUR backend.
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &[("FZPM_BACKENDS", "pacman")],
    );
    assert_success(&primed);

    let fzf_pid = env.dir.path().join("signal-fzf.pid");
    let session_copy = env.dir.path().join("signal-session.path");
    let fzf_marker = env.dir.path().join("signal-fzf-exit");
    let fzf = fake_fzf(
        env,
        "#!/bin/sh\ntrap 'printf \"%s\\n\" 130 > \"$FZPM_TEST_FZF_MARKER\"; exit 130' INT\nprintf '%s\\n' \"$$\" > \"$FZPM_TEST_FZF_PID\"\nprintf '%s\\n' \"$FZPM_SESSION_INDEX\" > \"$FZPM_TEST_SESSION_COPY\"\nwhile IFS= read -r _; do :; done\n",
    );

    SignalPickerFiles {
        slow,
        slow_pid,
        fzf,
        fzf_pid,
        session_copy,
        fzf_marker,
    }
}

#[cfg(target_os = "linux")]
struct SpawnedPicker {
    child: Option<std::process::Child>,
    stdin: Option<std::process::ChildStdin>,
    pgid: Option<libc::pid_t>,
}

#[cfg(target_os = "linux")]
impl SpawnedPicker {
    fn new(child: std::process::Child, stdin: std::process::ChildStdin) -> Self {
        Self {
            child: Some(child),
            stdin: Some(stdin),
            pgid: None,
        }
    }

    fn set_pgid(&mut self, pgid: libc::pid_t) {
        self.pgid = Some(pgid);
    }

    /// Type a real Ctrl+C on the pseudo-terminal. With ISIG enabled the
    /// kernel's line discipline delivers SIGINT to the foreground process
    /// group, which is what an interactive Ctrl+C does.
    fn send_ctrl_c(&mut self) {
        let stdin = self.stdin.as_mut().expect("picker stdin");
        stdin.write_all(b"\x03").expect("type Ctrl+C");
        stdin.flush().expect("flush Ctrl+C");
    }

    fn wait_for_file(&mut self, path: &std::path::Path) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !path.exists() {
            if std::time::Instant::now() >= deadline {
                self.cleanup();
                panic!("timed out waiting for {}", path.display());
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn finish(mut self, what: &str) -> std::process::Output {
        self.stdin.take();
        let pgid = self.pgid.expect("picker process group");
        let child = self.child.take().expect("picker child");
        let output = finish_signal_picker(child, pgid, what);
        self.pgid = None;
        output
    }

    fn cleanup(&mut self) {
        if let Some(pgid) = self.pgid.take() {
            // SAFETY: `pgid` is the fake picker session's process group.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.stdin.take();
    }
}

#[cfg(target_os = "linux")]
impl Drop for SpawnedPicker {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[cfg(target_os = "linux")]
fn spawn_signal_picker(env: &TestEnv, files: &SignalPickerFiles) -> SpawnedPicker {
    let exe = env!("CARGO_BIN_EXE_fzpm");
    let mut command = Command::new("script");
    command
        .arg("-qec")
        .arg(format!("{exe} install"))
        .arg("/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    env.apply_env(&mut command);
    command
        .env("FZPM_BACKENDS", "pacman,aur")
        .env("FZPM_AUR_HELPER", files.slow.to_str().unwrap())
        .env("FZPM_FZF_CMD", files.fzf.to_str().unwrap())
        .env("FZPM_TEST_FZF_PID", files.fzf_pid.to_str().unwrap())
        .env(
            "FZPM_TEST_SESSION_COPY",
            files.session_copy.to_str().unwrap(),
        )
        .env("FZPM_TEST_FZF_MARKER", files.fzf_marker.to_str().unwrap());
    let mut child = command.spawn().expect("spawn script");
    let stdin = child.stdin.take().expect("stdin");
    SpawnedPicker::new(child, stdin)
}

#[cfg(target_os = "linux")]
fn checked_pgid(pid: libc::pid_t) -> libc::pid_t {
    // SAFETY: plain syscalls; `pid` came from a live process in the fake
    // picker session.
    let pgid = unsafe { libc::getpgid(pid) };
    assert!(pgid > 1, "invalid process group {pgid} for pid {pid}");
    assert_ne!(
        pgid,
        unsafe { libc::getpgrp() },
        "refusing to signal the test runner's process group"
    );
    pgid
}

#[cfg(target_os = "linux")]
fn signal_picker_pgid(files: &SignalPickerFiles) -> libc::pid_t {
    let pid: libc::pid_t = fs::read_to_string(&files.fzf_pid)
        .expect("fzf pid file")
        .trim()
        .parse()
        .expect("fzf pid");
    checked_pgid(pid)
}

#[cfg(target_os = "linux")]
fn session_owner_pid(path: &str) -> libc::pid_t {
    let name = std::path::Path::new(path)
        .file_name()
        .expect("session file name")
        .to_string_lossy()
        .to_string();
    name.strip_prefix("session-")
        .and_then(|rest| rest.strip_suffix(".tsv"))
        .and_then(|pid| pid.parse().ok())
        .unwrap_or_else(|| panic!("unexpected session path {name}"))
}

#[cfg(target_os = "linux")]
fn finish_signal_picker(
    mut child: std::process::Child,
    pgid: libc::pid_t,
    what: &str,
) -> std::process::Output {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if child.try_wait().expect("try_wait").is_some() {
            break;
        }
        if std::time::Instant::now() >= deadline {
            // Best effort cleanup before failing so a regression does not hang
            // the test process.
            // SAFETY: the process group belongs to the fake picker session.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
            let _ = child.kill();
            let output = child.wait_with_output().expect("wait for timed-out picker");
            panic!(
                "picker did not exit {what}: stdout:\n{}\nstderr:\n{}",
                stdout(&output),
                stderr(&output)
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    child.wait_with_output().expect("wait for picker")
}

#[cfg(target_os = "linux")]
fn wait_for_pid_exit(pid: &str) -> bool {
    let path = format!("/proc/{pid}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::path::Path::new(&path).exists() {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    true
}

#[cfg(target_os = "linux")]
#[test]
fn picker_sigint_cleans_up_refresh_and_session() {
    if !has_program("script") {
        eprintln!("skipping: `script` is not available for the pty test");
        return;
    }
    let env = TestEnv::new();
    let files = signal_picker_files(&env);
    let mut picker = spawn_signal_picker(&env, &files);

    picker.wait_for_file(&files.fzf_pid);
    let pgid = signal_picker_pgid(&files);
    picker.set_pgid(pgid);
    picker.wait_for_file(&files.session_copy);
    picker.wait_for_file(&files.slow_pid);

    // Type Ctrl+C on the pseudo-terminal instead of calling `kill`, so the
    // kernel's line discipline delivers SIGINT to the foreground process
    // group the same way an interactive Ctrl+C does. The fake picker does not
    // disable ISIG, so this exercises the signal path; real fzf consumes
    // Ctrl+C as a key instead, and that exit-130 path is covered by the
    // cancellation tests.
    picker.send_ctrl_c();

    let output = picker.finish("after Ctrl+C");
    assert_eq!(
        output.status.code(),
        Some(130),
        "stdout:\n{}\nstderr:\n{}",
        stdout(&output),
        stderr(&output)
    );

    // Prove the fake fzf actually received the terminal-style signal instead
    // of exiting for some unrelated reason.
    assert_eq!(
        fs::read_to_string(&files.fzf_marker)
            .expect("fzf SIGINT marker")
            .trim(),
        "130"
    );

    let session_path = fs::read_to_string(&files.session_copy).expect("session path");
    let session_path = session_path.trim();
    assert!(
        !session_path.is_empty(),
        "the picker did not record a session"
    );
    assert!(
        !std::path::Path::new(session_path).exists(),
        "Ctrl+C left the session file behind: {session_path}"
    );

    let slow_pid = fs::read_to_string(&files.slow_pid).expect("slow backend pid");
    assert!(
        wait_for_pid_exit(slow_pid.trim()),
        "Ctrl+C left refresh child {} running",
        slow_pid.trim()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn picker_sigint_during_refresh_wait_cleans_up() {
    if !has_program("script") {
        eprintln!("skipping: `script` is not available for the pty test");
        return;
    }
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    let slow_pid = env.dir.path().join("wait-paru.pid");
    let slow = env.script(
        "paru",
        &format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n",
            slow_pid.display()
        ),
    );
    // Prime with pacman only so the picker starts a cancellable AUR refresh.
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &[("FZPM_BACKENDS", "pacman")],
    );
    assert_success(&primed);

    let session_copy = env.dir.path().join("wait-session.path");
    let fzf_marker = env.dir.path().join("wait-fzf-exit");
    // The picker exits immediately with a selection; it must not read the
    // list to EOF, because the slow AUR refresh keeps that pipe open.
    let fzf = fake_fzf(
        &env,
        "#!/bin/sh\nprintf '%s\\n' \"$FZPM_SESSION_INDEX\" > \"$FZPM_TEST_SESSION_COPY\"\nprintf 'foo\\tpacman:::foo\\n'\nprintf done > \"$FZPM_TEST_FZF_MARKER\"\nexit 0\n",
    );

    let exe = env!("CARGO_BIN_EXE_fzpm");
    let mut command = Command::new("script");
    command
        .arg("-qec")
        .arg(format!("{exe} install"))
        .arg("/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    env.apply_env(&mut command);
    command
        .env("FZPM_BACKENDS", "pacman,aur")
        .env("FZPM_AUR_HELPER", slow.to_str().unwrap())
        .env("FZPM_FZF_CMD", fzf.to_str().unwrap())
        .env("FZPM_TEST_SESSION_COPY", session_copy.to_str().unwrap())
        .env("FZPM_TEST_FZF_MARKER", fzf_marker.to_str().unwrap());
    let mut child = command.spawn().expect("spawn script");
    let stdin = child.stdin.take().expect("stdin");
    let mut picker = SpawnedPicker::new(child, stdin);

    picker.wait_for_file(&fzf_marker);
    picker.wait_for_file(&slow_pid);
    let session_path = fs::read_to_string(&session_copy).expect("session path");
    let session_path = session_path.trim().to_string();
    let fzpm_pid = session_owner_pid(&session_path);
    picker.set_pgid(checked_pgid(fzpm_pid));

    // Let fzpm leave the picker and enter the refresh wait before interrupting,
    // so this covers the post-picker path rather than the cancel path.
    std::thread::sleep(std::time::Duration::from_millis(300));

    // SAFETY: `fzpm_pid` is the live picker process from the session file.
    let sent = unsafe { libc::kill(fzpm_pid, libc::SIGINT) };
    assert_eq!(
        sent,
        0,
        "send SIGINT during the refresh wait: {}",
        std::io::Error::last_os_error()
    );

    let output = picker.finish("after SIGINT during the refresh wait");
    assert_eq!(
        output.status.code(),
        Some(130),
        "stdout:\n{}\nstderr:\n{}",
        stdout(&output),
        stderr(&output)
    );
    assert!(
        !std::path::Path::new(&session_path).exists(),
        "Ctrl+C during the refresh wait left the session file behind: {session_path}"
    );
    let slow_pid = fs::read_to_string(&slow_pid).expect("slow backend pid");
    assert!(
        wait_for_pid_exit(slow_pid.trim()),
        "Ctrl+C during the refresh wait left refresh child {} running",
        slow_pid.trim()
    );
    assert!(
        !stdout(&output).contains("Installation complete"),
        "Ctrl+C during the refresh wait still installed the package:\n{}",
        stdout(&output)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn picker_direct_sigint_forwards_to_fzf() {
    if !has_program("script") {
        eprintln!("skipping: `script` is not available for the pty test");
        return;
    }
    let env = TestEnv::new();
    let files = signal_picker_files(&env);
    let mut picker = spawn_signal_picker(&env, &files);

    picker.wait_for_file(&files.fzf_pid);
    let pgid = signal_picker_pgid(&files);
    picker.set_pgid(pgid);
    picker.wait_for_file(&files.session_copy);
    picker.wait_for_file(&files.slow_pid);

    let session_path = fs::read_to_string(&files.session_copy).expect("session path");
    let session_path = session_path.trim().to_string();
    let fzpm_pid = session_owner_pid(&session_path);
    // SAFETY: `fzpm_pid` comes from the session file naming convention.
    let sent = unsafe { libc::kill(fzpm_pid, libc::SIGINT) };
    assert_eq!(
        sent,
        0,
        "send direct SIGINT: {}",
        std::io::Error::last_os_error()
    );

    let output = picker.finish("after direct SIGINT");
    assert_eq!(
        output.status.code(),
        Some(130),
        "stdout:\n{}\nstderr:\n{}",
        stdout(&output),
        stderr(&output)
    );
    assert_eq!(
        fs::read_to_string(&files.fzf_marker)
            .expect("fzf SIGINT marker")
            .trim(),
        "130",
        "the direct SIGINT was not forwarded to fzf"
    );
    assert!(
        !std::path::Path::new(&session_path).exists(),
        "direct SIGINT left the session file behind: {session_path}"
    );

    let slow_pid = fs::read_to_string(&files.slow_pid).expect("slow backend pid");
    assert!(
        wait_for_pid_exit(slow_pid.trim()),
        "direct SIGINT left refresh child {} running",
        slow_pid.trim()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn picker_sigkill_backstop_stops_refresh_child() {
    if !has_program("script") {
        eprintln!("skipping: `script` is not available for the pty test");
        return;
    }
    let env = TestEnv::new();
    let files = signal_picker_files(&env);
    let mut picker = spawn_signal_picker(&env, &files);

    picker.wait_for_file(&files.fzf_pid);
    let pgid = signal_picker_pgid(&files);
    picker.set_pgid(pgid);
    picker.wait_for_file(&files.session_copy);
    picker.wait_for_file(&files.slow_pid);

    let session_path = fs::read_to_string(&files.session_copy).expect("session path");
    let fzpm_pid = session_owner_pid(session_path.trim());
    // SAFETY: `fzpm_pid` comes from the session file naming convention.
    let sent = unsafe { libc::kill(fzpm_pid, libc::SIGKILL) };
    assert_eq!(sent, 0, "kill fzpm: {}", std::io::Error::last_os_error());

    let output = picker.finish("after SIGKILL");
    assert!(
        !output.status.success(),
        "a SIGKILLed picker unexpectedly succeeded"
    );

    let slow_pid = fs::read_to_string(&files.slow_pid).expect("slow backend pid");
    assert!(
        wait_for_pid_exit(slow_pid.trim()),
        "PDEATHSIG did not stop refresh child {} after fzpm was killed",
        slow_pid.trim()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn picker_restores_sigint_before_actions() {
    if !has_program("script") {
        eprintln!("skipping: `script` is not available for the pty test");
        return;
    }
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    let primed = env.run(&["cache", "refresh", "--mode", "available", "--json"]);
    assert_success(&primed);
    env.clear_log();

    let session_copy = env.dir.path().join("restore-session.path");
    let fzf = fake_fzf(
        &env,
        "#!/bin/sh\nprintf '%s\\n' \"$FZPM_SESSION_INDEX\" > \"$FZPM_TEST_SESSION_COPY\"\ncat >/dev/null\nprintf 'foo\\tpacman:::foo\\n'\nexit 0\n",
    );

    let exe = env!("CARGO_BIN_EXE_fzpm");
    let mut command = Command::new("script");
    command
        .arg("-qec")
        .arg(format!("{exe} install"))
        .arg("/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    env.apply_env(&mut command);
    command
        .env("FZPM_FZF_CMD", fzf.to_str().unwrap())
        .env("FZPM_TEST_SESSION_COPY", session_copy.to_str().unwrap())
        .env("FZPM_CONFIRM", "1");
    // The suite runs this layer in a background subshell, where SIGINT is
    // inherited as ignored. Start from the disposition an interactive fzpm
    // would have so the post-picker SIGINT assertion is meaningful.
    use std::os::unix::process::CommandExt;
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            Ok(())
        });
    }
    let mut child = command.spawn().expect("spawn script");
    let stdin = child.stdin.take().expect("stdin");
    let mut picker = SpawnedPicker::new(child, stdin);

    picker.wait_for_file(&session_copy);
    let session_path = fs::read_to_string(&session_copy)
        .expect("session path")
        .trim()
        .to_string();
    let fzpm_pid = session_owner_pid(&session_path);
    let pgid = checked_pgid(fzpm_pid);
    picker.set_pgid(pgid);

    // The picker removes the session file after selection and before the
    // confirmation prompt. Once it is gone, Ctrl+C must no longer be swallowed.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::path::Path::new(&session_path).exists() {
        if std::time::Instant::now() >= deadline {
            panic!("picker did not finish before the confirmation prompt");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // SAFETY: `fzpm_pid` is the live picker process from the session file.
    let sent = unsafe { libc::kill(fzpm_pid, libc::SIGINT) };
    assert_eq!(
        sent,
        0,
        "send SIGINT after the picker: {}",
        std::io::Error::last_os_error()
    );

    let output = picker.finish("after confirmation SIGINT");
    assert_eq!(
        output.status.code(),
        Some(130),
        "stdout:\n{}\nstderr:\n{}",
        stdout(&output),
        stderr(&output)
    );
    assert!(
        !stdout(&output).contains("Installation complete"),
        "Ctrl+C at the confirmation prompt still installed the package:\n{}",
        stdout(&output)
    );
    assert!(
        !env.log_contents().contains("pacman -S --needed"),
        "Ctrl+C at the confirmation prompt ran pacman:\n{}",
        env.log_contents()
    );
}

#[test]
fn picker_cancel_kills_background_refresh() {
    let env = TestEnv::new();
    env.pacman_script();
    let slow_pid = env.dir.path().join("cancel-paru.pid");
    let slow = env.script(
        "paru",
        &format!(
            "#!/bin/sh\necho $$ > '{}'\nsleep 5\nexit 0\n",
            slow_pid.display()
        ),
    );
    env.add_sync("extra", "foo", "1.0-1", "foo");

    // Prime only with pacman, so the picker still has a cache to show and
    // starts a background refresh for the AUR backend.
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &[("FZPM_BACKENDS", "pacman")],
    );
    assert_success(&primed);

    // Give the refresh time to start, then cancel the picker.
    let fzf = fake_fzf(&env, "#!/bin/sh\nsleep 0.3\nexit 1\n");
    let output = env.run_with_env(
        &["install"],
        &[
            ("FZPM_BACKENDS", "pacman,aur"),
            ("FZPM_AUR_HELPER", slow.to_str().unwrap()),
            ("FZPM_FZF_CMD", fzf.to_str().unwrap()),
        ],
    );
    assert_eq!(output.status.code(), Some(130));
    let pid = fs::read_to_string(&slow_pid)
        .expect("slow backend recorded its pid")
        .trim()
        .to_string();
    let started = std::time::Instant::now();
    while std::path::Path::new(&format!("/proc/{pid}")).exists()
        && started.elapsed() < std::time::Duration::from_secs(2)
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "cancelled picker left refresh child {pid} running"
    );
}

#[test]
fn picker_forwards_the_cli_backend_filter_to_the_preview_environment() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&refreshed);

    let fzf = fake_fzf(
        &env,
        r#"#!/bin/sh
printf 'BACKENDS=%s\n' "${FZPM_BACKENDS-unset}" >> "$FZPM_TEST_LOG"
cat >/dev/null
exit 1
"#,
    );
    env.clear_log();
    let output = env.run_with_env(
        &["--backend", "aur", "--no-refresh", "install"],
        &[
            ("FZPM_BACKENDS", "pacman,aur"),
            ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
            ("FZPM_FZF_CMD", fzf.to_str().unwrap()),
        ],
    );
    assert_eq!(output.status.code(), Some(130));
    assert!(
        env.log_contents().contains("BACKENDS=aur"),
        "the preview did not receive the CLI backend filter:\n{}",
        env.log_contents()
    );
}

#[test]
fn backend_filter_hides_rows_from_disabled_backends() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&refreshed);

    let input = env.dir.path().join("fzf-input.tsv");
    let fzf = fake_fzf(
        &env,
        &format!("#!/bin/sh\ncat > '{}'\nexit 1\n", input.to_string_lossy()),
    );
    let output = env.run_with_env(
        &["--backend", "pacman", "--no-refresh", "install"],
        &[
            ("FZPM_BACKENDS", "pacman,aur"),
            ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
            ("FZPM_FZF_CMD", fzf.to_str().unwrap()),
        ],
    );
    assert_eq!(output.status.code(), Some(130));
    let listed = fs::read_to_string(&input).unwrap();
    assert!(
        listed.contains("foo"),
        "the pacman row disappeared:\n{listed}"
    );
    assert!(
        !listed.contains("slow-aur"),
        "the picker listed a disabled AUR row:\n{listed}"
    );

    let list = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "--no-refresh",
            "list",
            "--available",
            "--json",
        ],
        &both,
    );
    assert_success(&list);
    let json = json_array(&list);
    assert!(
        json.as_array()
            .unwrap()
            .iter()
            .all(|pkg| pkg["name"] != "slow-aur"),
        "list showed a disabled AUR row:\n{json}"
    );

    let search = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "--no-refresh",
            "search",
            "slow-aur",
            "--json",
        ],
        &both,
    );
    assert_eq!(search.status.code(), Some(1), "{}", stderr(&search));
    assert!(
        json_array(&search).as_array().unwrap().is_empty(),
        "search returned a disabled AUR row:\n{}",
        stdout(&search)
    );
}

#[test]
fn filtered_refresh_preserves_rows_from_disabled_backends() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&primed);

    // Refresh only one backend. The cache file is shared, so the other
    // backend's rows must be kept even though this run did not visit them.
    let filtered = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "cache",
            "refresh",
            "--mode",
            "available",
            "--json",
        ],
        &both,
    );
    assert_success(&filtered);

    let list = env.run_with_env(&["--no-refresh", "list", "--available", "--json"], &both);
    assert_success(&list);
    let names: Vec<String> = json_array(&list)
        .as_array()
        .unwrap()
        .iter()
        .map(|pkg| pkg["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.iter().any(|name| name == "foo"), "{names:?}");
    assert!(
        names.iter().any(|name| name == "slow-aur"),
        "a filtered refresh erased rows from a disabled backend: {names:?}"
    );
}

#[test]
fn filtered_refresh_does_not_leave_the_visible_cache_stale() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.add_sync("extra", "neovim", "0.11-1", "Fork of Vim");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&primed);

    // Make the snapshot stale first, so the filtered refreshes below exercise
    // the preservation path rather than starting from a current generation.
    let bumped = env.run_with_env(
        &["--backend", "pacman", "--yes", "install", "pacman:neovim"],
        &both,
    );
    assert_success(&bumped);
    let before = env.run_with_env(&["--backend", "pacman", "cache", "info", "--json"], &both);
    assert_success(&before);
    let before_json = json_array(&before);
    let available = before_json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "available")
        .expect("available cache info");
    assert_eq!(available["stale"], true, "{before_json}");

    // Repeated filtered refreshes must not pin the global generation to the
    // old one forever just because disabled-backend rows are preserved.
    for _ in 0..3 {
        let filtered = env.run_with_env(
            &[
                "--backend",
                "pacman",
                "cache",
                "refresh",
                "--mode",
                "available",
                "--json",
            ],
            &both,
        );
        assert_success(&filtered);
    }
    let info = env.run_with_env(&["--backend", "pacman", "cache", "info", "--json"], &both);
    assert_success(&info);
    let json = json_array(&info);
    let available = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "available")
        .expect("available cache info");
    assert_eq!(
        available["stale"], false,
        "a refreshed visible backend must not stay stale because another backend is disabled: {json}"
    );

    // The disabled backend's rows survive in the shared snapshot.
    let list = env.run_with_env(&["--no-refresh", "list", "--available", "--json"], &both);
    assert_success(&list);
    let names: Vec<String> = json_array(&list)
        .as_array()
        .unwrap()
        .iter()
        .map(|pkg| pkg["name"].as_str().unwrap().to_string())
        .collect();
    assert!(
        names.iter().any(|name| name == "slow-aur"),
        "the filtered refresh erased the AUR row: {names:?}"
    );

    // Re-enabling the preserved backend makes its missing statistics visible,
    // so the cache is stale until that backend is refreshed.
    let reenabled = env.run_with_env(
        &["--backend", "pacman,aur", "cache", "info", "--json"],
        &both,
    );
    assert_success(&reenabled);
    let json = json_array(&reenabled);
    let available = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "available")
        .expect("available cache info");
    assert_eq!(
        available["stale"], true,
        "re-enabling a preserved backend must make its old rows stale: {json}"
    );
}

#[test]
fn cache_refresh_preserves_rows_from_a_failed_backend() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.add_sync("extra", "neovim", "0.11-1", "Fork of Vim");
    let no_home = env.dir.path().join("no-home");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
        ("HOME", no_home.to_str().unwrap()),
    ];
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&primed);

    // A synchronous refresh must preserve a failing backend's rows just like
    // the picker refresh does.
    env.script("paru", "#!/bin/sh\necho 'aur offline' >&2\nexit 4\n");
    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&refreshed);

    let list = env.run_with_env(&["--no-refresh", "list", "--available", "--json"], &both);
    assert_success(&list);
    let names: Vec<String> = json_array(&list)
        .as_array()
        .unwrap()
        .iter()
        .map(|pkg| pkg["name"].as_str().unwrap().to_string())
        .collect();
    assert!(
        names.iter().any(|name| name == "slow-aur"),
        "a failed backend lost its previous rows during cache refresh: {names:?}"
    );
}

#[test]
fn fresh_empty_update_cache_is_usable_without_refresh() {
    let env = TestEnv::new();
    env.pacman_script();
    env.checkupdates_script("2");
    env.add_sync("extra", "foo", "1.0-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");

    let refreshed = env.run(&["cache", "refresh", "--mode", "updates", "--json"]);
    assert_success(&refreshed);
    assert_eq!(json_array(&refreshed)["total"], 0);

    // An empty snapshot that was successfully refreshed means "no updates",
    // not "no cache"; --no-refresh must report an empty list, not an error.
    let list = env.run(&["--no-refresh", "list", "--updates", "--json"]);
    assert_success(&list);
    assert!(
        json_array(&list).as_array().unwrap().is_empty(),
        "{}",
        stdout(&list)
    );

    // The empty update flow is a completed action, so --json still emits its
    // result object even though no picker opens and no command runs.
    let empty = env.run(&["--no-refresh", "--json", "update"]);
    assert_success(&empty);
    let result = json_array(&empty);
    assert_eq!(result["success"], true, "{result}");
    assert_eq!(result["message"], "No updates available.", "{result}");
    assert_eq!(result["commands"].as_array().unwrap().len(), 0, "{result}");
}

#[test]
fn explicit_name_from_disabled_backend_is_rejected() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&refreshed);
    env.clear_log();

    let blocked = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "--yes",
            "--no-refresh",
            "install",
            "slow-aur",
        ],
        &both,
    );
    assert_eq!(blocked.status.code(), Some(2), "{}", stderr(&blocked));
    let err = stderr(&blocked);
    assert!(
        err.contains("disabled") && err.contains("aur"),
        "the disabled backend must be named:\n{err}"
    );
    assert!(
        !env.log_contents().contains("pacman -S "),
        "the disabled package must not be handed to pacman:\n{}",
        env.log_contents()
    );
}

#[test]
fn disabled_backend_name_is_rejected_after_a_refresh() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    let aur_only = [
        ("FZPM_BACKENDS", "aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &aur_only,
    );
    assert_success(&refreshed);
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];

    // Bump the generation with a successful pacman action, making the AUR row
    // stale. Stale ownership evidence is still better than passing the name to
    // a different manager.
    let bumped = env.run_with_env(
        &["--backend", "pacman", "--yes", "install", "pacman:foo"],
        &both,
    );
    assert_success(&bumped);
    env.clear_log();

    // The visible pacman index is empty, so resolution refreshes and overwrites
    // the cache; the pre-refresh snapshot must still identify the AUR owner.
    let blocked = env.run_with_env(
        &["--backend", "pacman", "--yes", "install", "slow-aur"],
        &both,
    );
    assert_eq!(blocked.status.code(), Some(2), "{}", stderr(&blocked));
    assert!(
        stderr(&blocked).contains("disabled") && stderr(&blocked).contains("aur"),
        "{}",
        stderr(&blocked)
    );
    assert!(
        !env.log_contents().contains("pacman -S "),
        "the disabled AUR package reached pacman:\n{}",
        env.log_contents()
    );
}

#[test]
fn picker_keeps_a_stale_cache_stale_when_a_backend_fails() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.add_sync("extra", "neovim", "0.11-1", "Fork of Vim");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&primed);
    let bumped = env.run_with_env(
        &["--backend", "pacman", "--yes", "install", "pacman:neovim"],
        &both,
    );
    assert_success(&bumped);

    // The background refresh preserves the failed AUR rows. Because the
    // previous cache was stale, those rows must not be marked fresh.
    let failing = env.script("paru-fail", "#!/bin/sh\necho 'aur offline' >&2\nexit 4\n");
    let no_home = env.dir.path().join("no-home");
    let fzf = selected_fzf(&env, "pacman:::neovim");
    let picker_env = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", failing.to_str().unwrap()),
        ("HOME", no_home.to_str().unwrap()),
        ("FZPM_FZF_CMD", fzf.to_str().unwrap()),
    ];
    let picker = env.run_with_env(&["--dry-run", "install"], &picker_env);
    assert_success(&picker);

    let info = env.run_with_env(&["cache", "info", "--json"], &both);
    assert_success(&info);
    let json = json_array(&info);
    let available = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "available")
        .expect("available cache info");
    assert_eq!(
        available["stale"], true,
        "a failed backend must keep the refreshed stale cache stale: {json}"
    );

    let list = env.run_with_env(&["--no-refresh", "list", "--available", "--json"], &both);
    assert_success(&list);
    let names: Vec<String> = json_array(&list)
        .as_array()
        .unwrap()
        .iter()
        .map(|pkg| pkg["name"].as_str().unwrap().to_string())
        .collect();
    assert!(
        names.iter().any(|name| name == "slow-aur"),
        "the failed backend's rows were lost: {names:?}"
    );
}

#[test]
fn picker_keeps_a_stale_update_cache_stale_when_a_backend_fails() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");
    let no_home = env.dir.path().join("no-home");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
        ("HOME", no_home.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &both);
    assert_success(&refreshed);
    let bumped = env.run_with_env(
        &["--backend", "pacman", "--yes", "install", "pacman:foo"],
        &both,
    );
    assert_success(&bumped);

    // Let the background refresh finish before fzf exits, so the picker
    // writer actually persists the failed refresh.
    env.script("paru", "#!/bin/sh\necho 'aur offline'\nexit 4\n");
    let fzf = fake_fzf(&env, "#!/bin/sh\ncat >/dev/null\nsleep 1.5\nexit 1\n");
    let output = env.run_with_env(
        &["update"],
        &[
            ("FZPM_BACKENDS", "pacman,aur"),
            ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
            ("HOME", no_home.to_str().unwrap()),
            ("FZPM_FZF_CMD", fzf.to_str().unwrap()),
        ],
    );
    assert_eq!(output.status.code(), Some(130), "{}", stderr(&output));

    let info = env.run_with_env(&["cache", "info", "--json"], &both);
    assert_success(&info);
    let json = json_array(&info);
    let updates = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "updates")
        .expect("updates cache info");
    assert_eq!(
        updates["stale"], true,
        "the picker must keep a failed stale update refresh stale: {json}"
    );
}

#[test]
fn filtered_refresh_on_a_stale_cache_keeps_ownership_evidence() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&primed);

    // Bump the generation so the cache is stale before the filtered refresh.
    let bumped = env.run_with_env(
        &["--backend", "pacman", "--yes", "install", "pacman:foo"],
        &both,
    );
    assert_success(&bumped);

    // This refresh cannot rebuild the AUR rows, so the written cache must
    // remain stale rather than relabelling the preserved rows as fresh.
    let filtered = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "cache",
            "refresh",
            "--mode",
            "available",
            "--json",
        ],
        &both,
    );
    assert_success(&filtered);

    let blocked = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "--no-refresh",
            "--yes",
            "--dry-run",
            "install",
            "slow-aur",
        ],
        &both,
    );
    assert_eq!(blocked.status.code(), Some(2), "{}", stderr(&blocked));
    assert!(
        stderr(&blocked).contains("disabled") && stderr(&blocked).contains("aur"),
        "{}",
        stderr(&blocked)
    );
    assert!(
        !stdout(&blocked).contains("pacman -S "),
        "the disabled AUR package was handed to pacman:\n{}",
        stdout(&blocked)
    );

    let list = env.run_with_env(&["--no-refresh", "list", "--available", "--json"], &both);
    assert_success(&list);
    let names: Vec<String> = json_array(&list)
        .as_array()
        .unwrap()
        .iter()
        .map(|pkg| pkg["name"].as_str().unwrap().to_string())
        .collect();
    assert!(
        names.iter().any(|name| name == "slow-aur"),
        "the filtered stale refresh erased the AUR row: {names:?}"
    );
}

#[test]
fn stale_update_refresh_with_a_failed_backend_stays_stale() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");
    let no_home = env.dir.path().join("no-home");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
        ("HOME", no_home.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &both);
    assert_success(&refreshed);

    // A successful action makes the update snapshot stale. A refresh in which
    // one backend fails must leave it stale even though the stale rows for
    // that backend are deliberately dropped rather than shown as current.
    let bumped = env.run_with_env(
        &["--backend", "pacman", "--yes", "install", "pacman:foo"],
        &both,
    );
    assert_success(&bumped);
    // The AUR update path treats a silent non-zero exit as "no updates", so
    // make the failure visible on stdout as a real error would be.
    env.script("paru", "#!/bin/sh\necho 'aur offline'\nexit 4\n");
    let failed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &both);
    assert_success(&failed);

    let info = env.run_with_env(&["cache", "info", "--json"], &both);
    assert_success(&info);
    let json = json_array(&info);
    let updates = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "updates")
        .expect("updates cache info");
    assert_eq!(
        updates["stale"], true,
        "a failed backend on a stale update snapshot must leave it stale: {json}"
    );
}

#[test]
fn full_upgrade_warns_when_the_cached_update_list_is_stale() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");
    refresh(&env, "updates");

    // A successful action invalidates the update rows, so the table must be
    // empty. The lead-in must not claim there were no cached rows: the rows
    // still exist, they are merely stale.
    let bumped = env.run(&["--yes", "install", "pacman:foo"]);
    assert_success(&bumped);
    let dry = env.run(&["--yes", "--dry-run", "update", "--all"]);
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        text.contains("Running a full upgrade"),
        "the stale rows must not be presented as current:\n{text}"
    );
    assert!(
        !text.contains("No cached updates"),
        "the lead-in must not claim that no cached rows exist:\n{text}"
    );
    assert!(
        !text.contains("1.0 → 1.1"),
        "the stale update table must not be shown:\n{text}"
    );
    assert!(
        stderr(&dry).contains("stale"),
        "the full upgrade must explain why the cached rows are missing:\n{}",
        stderr(&dry)
    );
}

#[test]
fn full_upgrade_shows_successful_rows_when_another_backend_failed() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");
    let no_home = env.dir.path().join("no-home");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
        ("HOME", no_home.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &both);
    assert_success(&refreshed);

    env.script("paru", "#!/bin/sh\necho 'aur offline'\nexit 4\n");
    let failed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &both);
    assert_success(&failed);
    assert_eq!(json_array(&failed)["stale"]["updates"], true);

    // The AUR refresh failed, but pacman's update row is still known and must
    // be shown in the table.
    let dry = env.run_with_env(&["--yes", "--dry-run", "update", "--all"], &both);
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        text.contains("Starting a full upgrade")
            && text.contains("pacman")
            && text.contains("foo")
            && text.contains("1.0-1 → 1.1-1"),
        "the full-upgrade table hid a successful backend's cached update:\n{text}"
    );
    assert!(
        stderr(&dry).contains("incomplete"),
        "the action must say that the cached update list is incomplete:\n{}",
        stderr(&dry)
    );
}

#[test]
fn full_upgrade_warns_when_a_backend_was_not_refreshed() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.script(
        "paru",
        r#"#!/bin/sh
case "$1" in
  -Sl) echo "aur slow-aur 1.0" ;;
  -Qua) echo "slow-aur 1.0 -> 1.1" ;;
esac
exit 0
"#,
    );
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_installed("slow-aur", "1.0-1", "AUR package");
    env.add_update("foo", "1.0-1", "1.1-1");
    let no_home = env.dir.path().join("no-home");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
        ("HOME", no_home.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &both);
    assert_success(&refreshed);

    // Rebuild only pacman. The AUR rows stay in the shared cache, but their
    // statistics are gone; re-enabling AUR must warn instead of silently
    // omitting the preserved rows.
    let filtered = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "cache",
            "refresh",
            "--mode",
            "updates",
            "--json",
        ],
        &both,
    );
    assert_success(&filtered);

    let dry = env.run_with_env(&["--yes", "--dry-run", "update", "--all"], &both);
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        text.contains("Starting a full upgrade")
            && text.contains("pacman")
            && text.contains("foo")
            && text.contains("1.0-1 → 1.1-1"),
        "the table lost the successfully refreshed backend's row:\n{text}"
    );
    assert!(
        stderr(&dry).contains("incomplete"),
        "the action must warn when a visible backend has no current statistics:\n{}",
        stderr(&dry)
    );
}

#[test]
fn pinned_name_for_an_unavailable_backend_is_rejected() {
    let env = TestEnv::new();
    env.pacman_script();
    let missing = env.dir.path().join("missing-flatpak");
    env.clear_log();
    let rejected = env.run_with_env(
        &["--yes", "install", "flatpak:org.example.App"],
        &[
            ("FZPM_BACKENDS", "pacman,flatpak"),
            ("FZPM_FLATPAK_CMD", missing.to_str().unwrap()),
        ],
    );
    assert_eq!(rejected.status.code(), Some(2), "{}", stderr(&rejected));
    assert!(
        stderr(&rejected).contains("enabled but not available"),
        "{}",
        stderr(&rejected)
    );
    assert!(
        !env.log_contents().contains("pacman -S "),
        "the pinned name was handed to another manager:\n{}",
        env.log_contents()
    );
}

#[test]
fn pinned_backend_name_ignores_a_disabled_same_name() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    let aur_only = [
        ("FZPM_BACKENDS", "aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &aur_only,
    );
    assert_success(&refreshed);
    env.clear_log();

    // `pacman:slow-aur` is an explicit request for pacman. A same-named AUR
    // cache row must not turn it into a disabled-backend error.
    let installed = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "--yes",
            "--no-refresh",
            "install",
            "pacman:slow-aur",
        ],
        &[
            ("FZPM_BACKENDS", "pacman,aur"),
            ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
        ],
    );
    assert_success(&installed);
    assert!(
        env.log_contents()
            .contains("pacman -S --needed --noconfirm -- slow-aur"),
        "{}",
        env.log_contents()
    );
}

#[test]
fn backend_filter_refreshes_an_empty_visible_update_cache() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.script(
        "paru",
        r#"#!/bin/sh
case "$1" in
  -Qua) echo "slow-aur 1.0 -> 1.1" ;;
esac
exit 0
"#,
    );
    env.add_installed("foo", "1.0-1", "foo");
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");
    refresh(&env, "updates");

    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let no_refresh = env.run_with_env(&["--backend", "aur", "--no-refresh", "update"], &both);
    assert_eq!(no_refresh.status.code(), Some(2), "{}", stderr(&no_refresh));
    assert!(
        stderr(&no_refresh).contains("enabled backends"),
        "{}",
        stderr(&no_refresh)
    );

    let input = env.dir.path().join("fzf-input.tsv");
    let fzf = fake_fzf(
        &env,
        &format!("#!/bin/sh\ncat > '{}'\nexit 130\n", input.to_string_lossy()),
    );
    let output = env.run_with_env(
        &["--backend", "aur", "update"],
        &[
            ("FZPM_BACKENDS", "pacman,aur"),
            ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
            ("FZPM_FZF_CMD", fzf.to_str().unwrap()),
        ],
    );
    assert_eq!(output.status.code(), Some(130));
    let listed = fs::read_to_string(&input).unwrap();
    assert!(
        listed.contains("__all__"),
        "the refreshed AUR update must show the ALL marker:\n{listed}"
    );
    assert!(
        listed.contains("slow-aur"),
        "the refreshed AUR update must appear:\n{listed}"
    );
}

#[test]
fn filtered_empty_cache_is_reported_consistently() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    let refreshed = env.run(&["cache", "refresh", "--mode", "available", "--json"]);
    assert_success(&refreshed);

    // Pin a helper so the AUR backend is available even on a CI host without
    // paru/yay; this test is about the filtered empty view, not a missing
    // backend (which has its own regression).
    let aur = env.aur_script();
    let helper = [("FZPM_AUR_HELPER", aur.to_str().unwrap())];
    let cases: &[&[&str]] = &[
        &[
            "--backend",
            "aur",
            "--no-refresh",
            "list",
            "--available",
            "--json",
        ],
        &["--backend", "aur", "--no-refresh", "install"],
    ];
    for args in cases {
        let output = env.run_with_env(args, &helper);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}\n{}",
            stderr(&output)
        );
        assert!(
            stderr(&output).contains("enabled backends"),
            "{args:?}\n{}",
            stderr(&output)
        );
    }
}

#[test]
fn mixed_ownership_does_not_reject_an_allowed_backend() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.script(
        "paru",
        r#"#!/bin/sh
case "$1" in
  -Sl) echo "aur foo 1.0" ;;
  -Qua) exit 1 ;;
esac
exit 0
"#,
    );
    env.add_installed("foo", "1.0-1", "repo foo");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    for mode in ["available", "installed"] {
        let refreshed = env.run_with_env(&["cache", "refresh", "--mode", mode, "--json"], &both);
        assert_success(&refreshed);
    }

    // `foo` is installed by pacman and also listed by the AUR. Filtering to
    // pacman must not turn the disabled AUR row into a hard error.
    let output = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "--no-refresh",
            "--yes",
            "--dry-run",
            "install",
            "foo",
        ],
        &both,
    );
    assert_success(&output);
    assert!(
        !stderr(&output).contains("disabled"),
        "a disabled backend rejected a name that an enabled backend also owns:\n{}",
        stderr(&output)
    );
}

#[test]
fn cached_rows_from_unavailable_backends_are_hidden() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.script(
        "paru",
        r#"#!/bin/sh
case "$1" in
  -Sl) echo "aur slow-aur 1.0" ;;
  -Qua) echo "slow-aur 1.0 -> 1.1" ;;
esac
exit 0
"#,
    );
    env.add_sync("extra", "foo", "1.0-1", "foo");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    for mode in ["available", "updates"] {
        let refreshed = env.run_with_env(&["cache", "refresh", "--mode", mode, "--json"], &both);
        assert_success(&refreshed);
    }

    // Keep the cache, but make the AUR helper disappear. Its rows must not be
    // reported or selectable now that the backend cannot run.
    let missing = env.dir.path().join("missing-paru");
    let hidden = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", missing.to_str().unwrap()),
    ];
    let list = env.run_with_env(&["--no-refresh", "list", "--available", "--json"], &hidden);
    assert_success(&list);
    let names: Vec<String> = json_array(&list)
        .as_array()
        .unwrap()
        .iter()
        .map(|pkg| pkg["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.iter().any(|name| name == "foo"), "{names:?}");
    assert!(
        !names.iter().any(|name| name == "slow-aur"),
        "list showed a row from an unavailable backend: {names:?}"
    );

    let input = env.dir.path().join("fzf-input.tsv");
    let fzf = fake_fzf(
        &env,
        &format!("#!/bin/sh\ncat > '{}'\nexit 1\n", input.to_string_lossy()),
    );
    let picker = env.run_with_env(
        &["--no-refresh", "install"],
        &[
            ("FZPM_BACKENDS", "pacman,aur"),
            ("FZPM_AUR_HELPER", missing.to_str().unwrap()),
            ("FZPM_FZF_CMD", fzf.to_str().unwrap()),
        ],
    );
    assert_eq!(picker.status.code(), Some(130));
    let listed = fs::read_to_string(&input).unwrap();
    assert!(listed.contains("foo"), "{listed}");
    assert!(
        !listed.contains("slow-aur"),
        "the picker listed a row from an unavailable backend: {listed}"
    );

    let dry = env.run_with_env(&["--yes", "--dry-run", "update", "--all"], &hidden);
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        !text.contains("slow-aur"),
        "the full-upgrade table showed a row from an unavailable backend:\n{text}"
    );
    assert!(text.contains("pacman -Syu --noconfirm"), "{text}");
}

#[test]
fn dry_run_does_not_refresh_an_empty_filtered_update_view() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");
    // Seed the update cache with a pacman row only, so the enabled apt view is
    // empty even though the cache as a whole is not.
    let refreshed = env.run(&["cache", "refresh", "--mode", "updates", "--json"]);
    assert_success(&refreshed);

    let apt_get = env.script(
        "apt-get",
        "#!/bin/sh\necho \"apt-get $*\" >> \"$FZPM_TEST_LOG\"\nexit 0\n",
    );
    let apt = env.script(
        "apt",
        r#"#!/bin/sh
echo "apt $*" >> "$FZPM_TEST_LOG"
case "$*" in
  *--upgradable*) printf 'bar/stable 1.1 amd64 [upgradable from: 1.0]\n' ;;
esac
exit 0
"#,
    );
    let lists = env.dir.path().join("apt-lists");
    fs::create_dir_all(&lists).unwrap();
    let status = env.dir.path().join("dpkg-status");
    fs::write(&status, "").unwrap();
    let both = [
        ("FZPM_BACKENDS", "pacman,apt"),
        ("FZPM_APT_GET", apt_get.to_str().unwrap()),
        ("FZPM_APT_LIST", apt.to_str().unwrap()),
        ("FZPM_APT_LISTS", lists.to_str().unwrap()),
        ("FZPM_DPKG_STATUS", status.to_str().unwrap()),
    ];
    env.clear_log();

    // A dry run uses the existing cache and never executes the empty view's
    // privileged refresh or rewrites the cache.
    let output = env.run_with_env(&["--backend", "apt", "--dry-run", "update"], &both);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("--dry-run does not refresh"),
        "{}",
        stderr(&output)
    );
    assert!(
        !env.log_contents().contains("apt-get update"),
        "dry run executed a privileged refresh:\n{}",
        env.log_contents()
    );
}

#[test]
fn full_upgrade_table_hides_disabled_backends() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.script(
        "paru",
        r#"#!/bin/sh
case "$1" in
  -Qua) echo "slow-aur 1.0 -> 1.1" ;;
esac
exit 0
"#,
    );
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_installed("slow-aur", "1.0-1", "AUR package");
    env.add_update("foo", "1.0-1", "1.1-1");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &both);
    assert_success(&refreshed);

    let dry = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "--yes",
            "--dry-run",
            "update",
            "--all",
        ],
        &both,
    );
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        !text.contains("slow-aur"),
        "the ALL table showed a disabled AUR row:\n{text}"
    );
    assert!(text.contains("pacman -Syu --noconfirm"), "{text}");
}

#[test]
fn picker_cancellation_unknown_selection_and_missing_fzf() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    refresh(&env, "available");
    refresh(&env, "installed");

    let cancel = fake_fzf(&env, "#!/bin/sh\ncat >/dev/null\nexit 1\n");
    let cancelled = env.run_with_env(&["install"], &[("FZPM_FZF_CMD", cancel.to_str().unwrap())]);
    assert_eq!(
        cancelled.status.code(),
        Some(130),
        "stderr={}",
        stderr(&cancelled)
    );
    let text = format!("{}{}", stdout(&cancelled), stderr(&cancelled));
    assert!(
        text.contains("Installation cancelled. Nothing was installed."),
        "{text}"
    );

    let empty = fake_fzf(&env, "#!/bin/sh\ncat >/dev/null\nexit 0\n");
    let empty_out = env.run_with_env(&["remove"], &[("FZPM_FZF_CMD", empty.to_str().unwrap())]);
    assert_eq!(empty_out.status.code(), Some(130));
    let text = format!("{}{}", stdout(&empty_out), stderr(&empty_out));
    assert!(
        text.contains("Removal cancelled. Nothing was removed."),
        "{text}"
    );

    let unknown = selected_fzf(&env, "unknown:::key");
    let unresolved = env.run_with_env(&["install"], &[("FZPM_FZF_CMD", unknown.to_str().unwrap())]);
    assert_eq!(
        unresolved.status.code(),
        Some(1),
        "stdout={}",
        stdout(&unresolved)
    );
    assert!(
        stderr(&unresolved).contains("could not be resolved from the cache"),
        "{}",
        stderr(&unresolved)
    );

    let missing = env.run_with_env(&["install"], &[("FZPM_FZF_CMD", "/definitely/not/here")]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        stderr(&missing).contains("failed to launch fzf"),
        "{}",
        stderr(&missing)
    );
    let sessions = fs::read_dir(env.cache.join("v11"))
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with("session-"))
                .count()
        })
        .unwrap_or(0);
    assert_eq!(sessions, 0, "a failed picker launch leaked a session file");
}

#[test]
fn picker_keeps_failed_backend_rows_and_handles_timeout() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.add_sync("extra", "neovim", "0.11-1", "Fork of Vim");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&primed);

    // Make the AUR backend fail. A transient failure must not wipe its old
    // rows from the cache.
    env.script("paru", "#!/bin/sh\necho 'aur offline' >&2\nexit 4\n");
    let fzf = selected_fzf(&env, "pacman:::neovim");
    let no_home = env.dir.path().join("no-home");
    let output = env.run_with_env(
        &["--yes", "install"],
        &[
            ("FZPM_BACKENDS", "pacman,aur"),
            ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
            ("FZPM_FZF_CMD", fzf.to_str().unwrap()),
            ("HOME", no_home.to_str().unwrap()),
        ],
    );
    assert_success(&output);
    let cached = env.run_with_env(&["--no-refresh", "list", "--available", "--json"], &both);
    assert_success(&cached);
    let names: Vec<String> = json_array(&cached)
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap().to_string())
        .collect();
    assert!(
        names.iter().any(|name| name == "slow-aur"),
        "failed backend rows were lost: {names:?}"
    );

    // A picker that exits immediately while a slow backend is still running
    // must not hang past --refresh-timeout.
    let timeout_env = TestEnv::new();
    timeout_env.pacman_script();
    let slow_pid = timeout_env.dir.path().join("slow-paru.pid");
    let slow = timeout_env.script(
        "paru",
        &format!(
            "#!/bin/sh\necho $$ > '{}'\nsleep 30\nexit 0\n",
            slow_pid.display()
        ),
    );
    timeout_env.add_sync("extra", "foo", "1.0-1", "foo");
    let primed = timeout_env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &[("FZPM_BACKENDS", "pacman")],
    );
    assert_success(&primed);
    // Do not exit before the background refresh has started the helper: the
    // cancellation path skips spawning a command when the token is already
    // cancelled, so an immediate exit can leave no child pid to inspect. The
    // bounded wait keeps a real failure from hanging the test.
    let wait_for_helper = format!(
        "#!/bin/sh\n\
         i=0\n\
         while [ ! -s '{pid}' ] && [ \"$i\" -lt 500 ]; do\n\
           sleep 0.01\n\
           i=$((i + 1))\n\
         done\n\
         exit 0\n",
        pid = slow_pid.display()
    );
    let immediate = fake_fzf(&timeout_env, &wait_for_helper);
    let started = std::time::Instant::now();
    let output = timeout_env.run_with_env(
        &["--refresh-timeout", "1", "install"],
        &[
            ("FZPM_BACKENDS", "pacman,aur"),
            ("FZPM_AUR_HELPER", slow.to_str().unwrap()),
            ("FZPM_FZF_CMD", immediate.to_str().unwrap()),
        ],
    );
    let elapsed = started.elapsed();
    // The helper sleeps for 30 seconds; a picker that waits for it cannot
    // finish in 10 seconds. Keep a generous margin so an instrumented run on
    // a loaded host still proves that the refresh was cancelled.
    assert!(
        elapsed.as_secs() < 10,
        "picker waited too long: {elapsed:?}"
    );
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        text.contains("still running") || text.contains("did not finish"),
        "{text}"
    );

    // The timeout must stop the refresh's package-manager child, not leave it
    // downloading in the background while the selected action begins.
    let pid = fs::read_to_string(&slow_pid)
        .expect("slow backend recorded its pid")
        .trim()
        .to_string();
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "cancelled refresh child {pid} is still running"
    );
}

#[test]
fn model_status_labels_and_display_variants() {
    use fzpm::model::{BackendId, Package, Status};

    let mut pkg = Package::new(BackendId::Custom("mine".into()), "custom", "", "thing", "1");
    pkg.description = "a custom thing".into();
    assert_eq!(pkg.source_label(), "mine");
    assert!(pkg.display().contains("thing"));
    assert!(!pkg.is_installed());
    pkg.status = Status::Installed;
    assert!(pkg.is_installed());
    assert!(pkg.display().starts_with('*'));

    for (id, label) in [
        (BackendId::Pacman, "pacman"),
        (BackendId::Aur, "AUR"),
        (BackendId::Flatpak, "flatpak"),
        (BackendId::Apt, "apt"),
        (BackendId::Dnf, "dnf"),
    ] {
        assert!(!id.label().is_empty());
        assert!(id.priority() > 0);
        let _ = Package::new(id, "", "", "x", "1").source_label();
        assert!(!label.is_empty());
    }

    let all = Package::all_marker();
    assert!(all.is_all_marker());
    assert!(all.display().contains("ALL"));
    assert_eq!(Status::Marker.code(), "m");
    assert_eq!(Status::parse("m"), Some(Status::Marker));
    assert_eq!(Status::parse("a"), Some(Status::Available));
    assert_eq!(Status::parse("i"), Some(Status::Installed));
    assert_eq!(
        Status::parse("u:1.0"),
        Some(Status::Upgrade { from: "1.0".into() })
    );
    assert_eq!(Status::parse("junk"), None);

    assert_eq!(BackendId::parse("arch"), Some(BackendId::Pacman));
    assert_eq!(BackendId::parse("debian"), Some(BackendId::Apt));
    assert_eq!(BackendId::parse("fedora"), Some(BackendId::Dnf));
    assert_eq!(
        BackendId::parse("custom"),
        Some(BackendId::Custom("custom".into()))
    );

    let mut a = Package::new(BackendId::Pacman, "core", "", "x", "1");
    let b = a.clone();
    assert_eq!(a, b);
    use std::collections::HashSet;
    let mut set = HashSet::new();
    set.insert(a.clone());
    assert!(set.contains(&b));
    a.version = "2".into();
    assert_eq!(a, b, "identity is the key, not the version");
}

#[test]
fn preview_reports_silent_failures_and_missing_commands() {
    let env = TestEnv::new();
    env.script(
        "pacman",
        r#"#!/bin/sh
case "$1" in
  -Slq) echo foo ;;
  -Sii) exit 7 ;;
  *) exit 0 ;;
esac
"#,
    );
    env.add_sync("extra", "foo", "1.0-1", "foo");
    refresh(&env, "available");

    let failed = env.run(&["__preview", "pacman:::foo"]);
    assert_success(&failed);
    assert!(
        stdout(&failed).contains("failed (exit status: 7)"),
        "{}",
        stdout(&failed)
    );

    let missing = env.run_with_env(
        &["__preview", "pacman:::foo"],
        &[("FZPM_PACMAN_CMD", "/definitely/not/a/program")],
    );
    assert_success(&missing);
    assert!(
        stdout(&missing).contains("failed to run"),
        "{}",
        stdout(&missing)
    );
}

#[test]
fn picker_update_cancel_empty_caches_and_no_commands() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_installed("foo", "1.0-1", "foo");
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");
    refresh(&env, "updates");
    let cancel = fake_fzf(&env, "#!/bin/sh\ncat >/dev/null\nexit 130\n");
    let cancelled = env.run_with_env(&["update"], &[("FZPM_FZF_CMD", cancel.to_str().unwrap())]);
    assert_eq!(cancelled.status.code(), Some(130));
    let text = format!("{}{}", stdout(&cancelled), stderr(&cancelled));
    assert!(
        text.contains("Update cancelled. Nothing was changed."),
        "{text}"
    );

    // Cancellation is still a completed result for automation: one JSON
    // object with the exit code, not an empty stdout.
    let cancelled_json = env.run_with_env(
        &["--json", "update"],
        &[("FZPM_FZF_CMD", cancel.to_str().unwrap())],
    );
    assert_eq!(cancelled_json.status.code(), Some(130));
    let json = json_array(&cancelled_json);
    assert_eq!(json["accepted"], false, "{json}");
    assert_eq!(json["success"], false, "{json}");
    assert_eq!(json["exit_code"], 130, "{json}");
    assert_eq!(
        json["message"], "Update cancelled. Nothing was changed.",
        "{json}"
    );

    let empty_available = TestEnv::new();
    empty_available.script("pacman", "#!/bin/sh\nexit 0\n");
    // Give checkupdates a real (empty) scratch database to sync so the
    // rootless refresh succeeds and the empty cache is genuinely current
    // rather than a failed-metadata fallback.
    empty_available.add_sync("extra", "unused", "1.0-1", "unused");
    empty_available.checkupdates_script("2");
    let output = empty_available.run(&["install"]);
    assert_success(&output);
    assert!(
        stdout(&output).contains("No packages are available for the enabled backends."),
        "{}",
        stdout(&output)
    );
    assert!(
        !stderr(&output).contains("cache refresh --mode available"),
        "a successfully refreshed empty cache must not suggest another refresh:\n{}",
        stderr(&output)
    );

    let empty_installed = TestEnv::new();
    empty_installed.script("pacman", "#!/bin/sh\nexit 0\n");
    let output = empty_installed.run(&["remove"]);
    assert_success(&output);
    assert!(
        stdout(&output).contains("No installed packages were found for the enabled backends."),
        "{}",
        stdout(&output)
    );
    assert!(
        !stderr(&output).contains("cache refresh --mode installed"),
        "a successfully refreshed empty cache must not suggest another refresh:\n{}",
        stderr(&output)
    );

    let flatpak_env = TestEnv::new();
    let flatpak = flatpak_env.script(
        "flatpak",
        "#!/bin/sh\ncase \"$1\" in list|remote-ls) exit 0 ;; esac\nexit 0\n",
    );
    let flatpak_envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let output =
        flatpak_env.run_with_env(&["--yes", "--dry-run", "update", "--all"], &flatpak_envs);
    assert_success(&output);
    assert!(
        stdout(&output).contains("No upgrade commands are needed for the enabled backends."),
        "{}",
        stdout(&output)
    );
    assert!(
        !stdout(&output).contains("Running a full upgrade"),
        "an empty plan must not claim an upgrade is running:\n{}",
        stdout(&output)
    );

    // A command that has nothing to do is still a completed result. --json
    // must emit one object with an empty command list, not an empty stdout.
    let json = flatpak_env.run_with_env(
        &["--yes", "--json", "--dry-run", "update", "--all"],
        &flatpak_envs,
    );
    assert_success(&json);
    let result = json_array(&json);
    assert_eq!(result["success"], true, "{result}");
    assert_eq!(result["dry_run"], true, "{result}");
    assert_eq!(result["exit_code"], 0, "{result}");
    assert_eq!(result["commands"].as_array().unwrap().len(), 0, "{result}");
    assert_eq!(
        result["message"],
        "No upgrade commands are needed for the enabled backends."
    );
}

#[test]
fn dry_run_resolves_manager_details_for_the_table() {
    let env = TestEnv::new();
    env.script(
        "pacman",
        r#"#!/bin/sh
case "$1" in
  -Slq) cat "$FZPM_TEST_SL" 2>/dev/null ;;
  -Qu) cat "$FZPM_TEST_QU" 2>/dev/null ;;
  -Si|-Sii)
    echo "pacman $*" >> "$FZPM_TEST_LOG"
    printf 'Repository      : extra\nName            : foo\nVersion         : 1.2.3-1\nDescription     : resolved by pacman\n'
    ;;
  *) exit 0 ;;
esac
"#,
    );
    env.checkupdates_script("0");
    env.add_sync("extra", "foo", "1.0-1", "foo");
    env.add_installed("foo", "0.9-1", "foo");
    env.add_update("foo", "0.9-1", "1.0-1");
    refresh(&env, "updates");
    env.clear_log();
    let dry = env.run(&["--yes", "--dry-run", "update", "foo"]);
    assert_success(&dry);
    let text = stdout(&dry);
    // Update rows come from the update cache: the manager's old/new versions
    // and the source already recorded during the refresh. A `pacman -Si` per
    // update would make large selections crawl.
    assert!(text.contains("0.9-1 → 1.0-1"), "{text}");
    assert!(text.contains("extra"), "{text}");
    assert!(!text.contains("1.2.3-1"), "{text}");
    assert!(
        !env.log_contents().contains("pacman -Si"),
        "updates must not resolve details one package at a time:\n{}",
        env.log_contents()
    );

    // Installs still resolve versions and sources, but with one batched
    // pacman -Si call instead of one process per package.
    let install_env = TestEnv::new();
    install_env.script(
        "pacman",
        r#"#!/bin/sh
case "$1" in
  -Slq) cat "$FZPM_TEST_SL" 2>/dev/null ;;
  -Si)
    echo "pacman $*" >> "$FZPM_TEST_LOG"
    shift
    while [ $# -gt 0 ]; do
      case "$1" in
        --dbpath) shift 2 ;;
        *)
          printf 'Repository      : extra\nName            : %s\nVersion         : 9.9-1\n\n' "$1"
          shift
          ;;
      esac
    done
    ;;
  *) exit 0 ;;
esac
"#,
    );
    install_env.add_sync("extra", "foo", "1.0-1", "foo");
    install_env.add_sync("extra", "bar", "1.0-1", "bar");
    let refreshed = install_env.run(&["cache", "refresh", "--mode", "available", "--json"]);
    assert_success(&refreshed);
    install_env.clear_log();
    let install = install_env.run(&["--yes", "--dry-run", "install", "foo", "bar"]);
    assert_success(&install);
    let text = stdout(&install);
    assert!(text.contains("9.9-1"), "{text}");
    let log = install_env.log_contents();
    let info_calls: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("pacman -Si"))
        .collect();
    assert_eq!(info_calls.len(), 1, "batched -Si calls:\n{log}");
    assert!(info_calls[0].contains("foo"), "{log}");
    assert!(info_calls[0].contains("bar"), "{log}");

    let flatpak_env = TestEnv::new();
    let flatpak = flatpak_env.script(
        "flatpak",
        r#"#!/bin/sh
case "$1" in
  remote-ls) printf 'org.example.App\tExample\t\tflathub\tstable\tx86_64\n' ;;
  search) printf 'org.example.App\tExample\t1.5\tstable\tflathub\n' ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let refreshed = flatpak_env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &envs,
    );
    assert_success(&refreshed);
    let dry = flatpak_env.run_with_env(
        &["--yes", "--dry-run", "install", "flatpak:org.example.App"],
        &envs,
    );
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(text.contains("1.5"), "{text}");
    assert!(text.contains("flatpak/flathub"), "{text}");
    assert!(
        !text.contains("--system") && !text.contains("--user"),
        "an available row has no installation scope; Flatpak must choose:\n{text}"
    );
}

#[test]
fn failed_update_refresh_is_not_reported_as_no_updates() {
    let env = TestEnv::new();
    let dnf = env.script("dnf", "#!/bin/sh\necho 'dnf exploded' >&2\nexit 7\n");
    let output = env.run_with_env(
        &["update"],
        &[
            ("FZPM_BACKENDS", "dnf"),
            ("FZPM_DNF_CMD", dnf.to_str().unwrap()),
        ],
    );
    assert_ne!(
        output.status.code(),
        Some(0),
        "a failed update refresh must not exit successfully; stdout:\n{}\nstderr:\n{}",
        stdout(&output),
        stderr(&output)
    );
    assert!(
        !stdout(&output).contains("No updates available."),
        "a failed update refresh must not claim that no updates exist:\n{}",
        stdout(&output)
    );
    assert!(
        stderr(&output).contains("dnf"),
        "the failed backend must be reported:\n{}",
        stderr(&output)
    );
}

#[test]
fn failed_checkupdates_fallback_is_not_reported_as_current() {
    let env = TestEnv::new();
    env.pacman_script();
    env.checkupdates_script("1");

    // `checkupdates` failed, so pacman fell back to the local sync database.
    // The empty result is not proof that the system is current.
    let refreshed = env.run(&["cache", "refresh", "--mode", "updates", "--json"]);
    assert_success(&refreshed);
    let summary = json_array(&refreshed);
    assert_eq!(summary["total"], 0, "{summary}");
    assert_eq!(
        summary["metadata_stale"]["updates"], true,
        "a failed checkupdates fallback must be recorded as stale metadata: {summary}"
    );
    assert!(
        stderr(&refreshed).contains("metadata that was not refreshed"),
        "the refresh must warn that local metadata was reused:\n{}",
        stderr(&refreshed)
    );

    let no_refresh = env.run(&["--no-refresh", "update"]);
    assert_eq!(
        no_refresh.status.code(),
        Some(2),
        "stdout:\n{}\nstderr:\n{}",
        stdout(&no_refresh),
        stderr(&no_refresh)
    );
    assert!(
        !stdout(&no_refresh).contains("No updates available."),
        "a failed checkupdates fallback must not claim there are no updates:\n{}",
        stdout(&no_refresh)
    );
    assert!(
        stderr(&no_refresh).contains("metadata"),
        "the error must explain the unrefreshed metadata:\n{}",
        stderr(&no_refresh)
    );

    let retry = env.run(&["update"]);
    assert_ne!(
        retry.status.code(),
        Some(0),
        "retrying the failed rootless refresh must not report a current empty view; stdout:\n{}\nstderr:\n{}",
        stdout(&retry),
        stderr(&retry)
    );
    assert!(
        !stdout(&retry).contains("No updates available."),
        "a failed checkupdates fallback must not claim there are no updates:\n{}",
        stdout(&retry)
    );
}

#[test]
fn successful_checkupdates_clears_a_picker_metadata_stale_flag() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_installed("foo", "1.0-1", "foo");
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");

    // First build the update cache while checkupdates fails and pacman falls
    // back to the local database. It has a real row, but its metadata is not
    // current.
    env.checkupdates_script("1");
    let refreshed = env.run(&["cache", "refresh", "--mode", "updates", "--json"]);
    assert_success(&refreshed);
    assert_eq!(
        json_array(&refreshed)["metadata_stale"]["updates"],
        true,
        "{}",
        stdout(&refreshed)
    );

    // The cache has a visible row, so the next picker starts from it and
    // refreshes in the background. A now-successful checkupdates must clear
    // the old flag instead of leaving the cache permanently stale.
    env.checkupdates_script("2");
    let fzf = fake_fzf(&env, "#!/bin/sh\ncat >/dev/null\nsleep 1.5\nexit 1\n");
    let picker = env.run_with_env(&["update"], &[("FZPM_FZF_CMD", fzf.to_str().unwrap())]);
    assert_eq!(picker.status.code(), Some(130), "{}", stderr(&picker));

    let info = env.run(&["cache", "info", "--json"]);
    assert_success(&info);
    let json = json_array(&info);
    let updates = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "updates")
        .expect("updates cache info");
    let pacman = updates["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stat| stat["backend"] == "pacman")
        .expect("pacman statistic");
    assert_eq!(
        pacman["metadata_stale"], false,
        "a successful rootless refresh must clear a previous failure: {updates}"
    );
    assert!(
        pacman["note"]
            .as_str()
            .is_some_and(|note| note.contains("fresh via checkupdates")),
        "the success note must replace the old failure note: {updates}"
    );
}

#[test]
fn picker_rootless_refresh_keeps_root_metadata_stale() {
    let env = TestEnv::new();
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");
    let marker = env.dir.path().join("has-updates");
    fs::write(&marker, b"1").unwrap();
    env.script(
        "pacman",
        &format!(
            r#"#!/bin/sh
case "$1" in
  -Slq) cat "$FZPM_TEST_SL" 2>/dev/null; exit 0 ;;
  -Qu) if [ -f '{}' ]; then cat "$FZPM_TEST_QU"; fi; exit 0 ;;
esac
exit 0
"#,
            marker.display()
        ),
    );
    // The fake sudo forwards the privileged refresh and the action. The test
    // host may be root, in which case fzpm runs the commands directly.
    env.script(
        "sudo",
        r#"#!/bin/sh
case "$1" in
  -n|-v) exit 0 ;;
  --preserve-env=*) shift; [ "${1:-}" = "--" ] && shift ;;
  --) shift ;;
esac
exec "$@"
"#,
    );
    let envs = [("FZPM_NO_SUDO", "")];

    // An explicit refresh runs pacman -Sy, so the non-empty update cache is
    // genuinely current and records a privileged-success note.
    let refreshed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &envs);
    assert_success(&refreshed);
    assert_eq!(json_array(&refreshed)["total"], 1);

    // A successful action supersedes that snapshot. The picker then starts
    // from the old rows and refreshes in the background, but no privileged
    // metadata refresh runs in that picker process.
    let bumped = env.run_with_env(&["--yes", "install", "pacman:foo"], &envs);
    assert_success(&bumped);
    fs::remove_file(&marker).unwrap();
    let fzf = fake_fzf(&env, "#!/bin/sh\ncat >/dev/null\nsleep 1.5\nexit 1\n");
    let picker = env.run_with_env(
        &["update"],
        &[
            ("FZPM_NO_SUDO", ""),
            ("FZPM_FZF_CMD", fzf.to_str().unwrap()),
        ],
    );
    assert_eq!(picker.status.code(), Some(130), "{}", stderr(&picker));

    let info = env.run_with_env(&["cache", "info", "--json"], &envs);
    assert_success(&info);
    let json = json_array(&info);
    let updates = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "updates")
        .expect("updates cache info after picker");
    let pacman = updates["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stat| stat["backend"] == "pacman")
        .expect("pacman statistic after picker");
    assert_eq!(
        pacman["metadata_stale"], true,
        "a rootless picker refresh cannot refresh privileged metadata: {updates}"
    );
    assert!(
        pacman["note"]
            .as_str()
            .is_some_and(|note| note.contains("metadata not refreshed")),
        "the stale reason must be recorded: {updates}"
    );

    let empty = env.run_with_env(&["--no-refresh", "--json", "update"], &envs);
    assert_eq!(
        empty.status.code(),
        Some(2),
        "stdout:\n{}\nstderr:\n{}",
        stdout(&empty),
        stderr(&empty)
    );
    let error = json_array(&empty);
    assert_eq!(error["success"], false, "{error}");
    assert!(
        !stdout(&empty).contains("No updates available."),
        "a rootless picker refresh must not turn into a current empty view:\n{}",
        stdout(&empty)
    );
}

#[test]
fn stale_empty_update_cache_without_refresh_is_not_a_no_updates_answer() {
    let env = TestEnv::new();
    env.pacman_script();
    env.checkupdates_script("2");
    env.add_sync("extra", "foo", "1.0-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");

    let refreshed = env.run(&["cache", "refresh", "--mode", "updates", "--json"]);
    assert_success(&refreshed);
    assert_eq!(json_array(&refreshed)["total"], 0);

    // A successful action bumps the generation, so the empty snapshot is no
    // longer a valid "nothing to upgrade" answer.
    let bumped = env.run(&["--yes", "install", "pacman:foo"]);
    assert_success(&bumped);

    let output = env.run(&["--no-refresh", "update"]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "stdout:\n{}\nstderr:\n{}",
        stdout(&output),
        stderr(&output)
    );
    assert!(
        stderr(&output).contains("stale"),
        "the stale empty cache must explain why it cannot answer:\n{}",
        stderr(&output)
    );
    assert!(
        !stdout(&output).contains("No updates available."),
        "a stale empty cache must not be reported as no updates:\n{}",
        stdout(&output)
    );
}

#[test]
fn filtered_refresh_reports_fresh_and_preserved_counts_consistently() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&primed);

    // Rebuild only pacman. The AUR rows stay in the cache, but they were not
    // refreshed, so the summary must separate the fresh rows from the total.
    let filtered = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "cache",
            "refresh",
            "--mode",
            "available",
            "--json",
        ],
        &both,
    );
    assert_success(&filtered);
    let summary = json_array(&filtered);
    assert_eq!(summary["modes"]["available"], 2, "{summary}");
    assert_eq!(summary["refreshed"]["available"], 1, "{summary}");
    assert_eq!(summary["total"], 2, "{summary}");

    // The metadata must reconcile: the mode count equals the sum of the
    // per-backend row counts, and the preserved backend is identifiable.
    let info = env.run_with_env(&["cache", "info", "--json"], &both);
    assert_success(&info);
    let json = json_array(&info);
    let available = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "available")
        .expect("available cache info");
    assert_eq!(available["count"], 2, "{available}");
    let stats = available["backends"].as_array().unwrap();
    let sum: u64 = stats
        .iter()
        .map(|stat| stat["count"].as_u64().unwrap())
        .sum();
    assert_eq!(sum, 2, "backend counts do not add up: {available}");
    let aur_stat = stats
        .iter()
        .find(|stat| stat["backend"] == "aur")
        .expect("preserved AUR statistic");
    assert_eq!(aur_stat["count"], 1, "{aur_stat}");
    assert_eq!(aur_stat["preserved"], true, "{aur_stat}");
}

#[test]
fn failed_rows_survive_a_view_stale_refresh() {
    let env = TestEnv::new();
    env.pacman_script();
    env.checkupdates_script("0");
    let aur = env.script(
        "paru",
        r#"#!/bin/sh
case "$1" in
  -Qua) echo "slow-aur 1.0 -> 1.1" ;;
esac
exit 0
"#,
    );
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
        ("FZPM_NO_SUDO", "1"),
    ];
    let primed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &both);
    assert_success(&primed);

    // The filtered refresh preserves the AUR rows, so the full view is stale
    // for coverage reasons even though its generation is still current.
    let filtered = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "cache",
            "refresh",
            "--mode",
            "updates",
            "--json",
        ],
        &both,
    );
    assert_success(&filtered);
    let info = env.run_with_env(&["cache", "info", "--json"], &both);
    assert_success(&info);
    let json = json_array(&info);
    let updates = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "updates")
        .expect("updates cache info");
    assert_eq!(updates["stale"], true, "{updates}");

    // A transient pacman failure must not erase pacman's otherwise current
    // rows merely because the other backend was preserved.
    let failing = env.script(
        "pacman-fail",
        "#!/bin/sh\ncase \"$1\" in\n  -Qu) echo 'pacman -Qu exploded' >&2; exit 4 ;;\nesac\nexit 0\n",
    );
    let refresh_envs = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
        ("FZPM_PACMAN_CMD", failing.to_str().unwrap()),
        ("FZPM_NO_SUDO", "1"),
    ];
    let failed = env.run_with_env(
        &["cache", "refresh", "--mode", "updates", "--json"],
        &refresh_envs,
    );
    assert_success(&failed);
    assert!(
        stderr(&failed).contains("pacman -Qu exploded"),
        "{}",
        stderr(&failed)
    );

    let list = env.run_with_env(&["--no-refresh", "list", "--updates", "--json"], &both);
    assert_success(&list);
    let names: Vec<String> = json_array(&list)
        .as_array()
        .unwrap()
        .iter()
        .map(|pkg| pkg["name"].as_str().unwrap().to_string())
        .collect();
    assert!(
        names.iter().any(|name| name == "foo"),
        "a view-only stale refresh erased the failed backend's rows: {names:?}"
    );
    assert!(
        names.iter().any(|name| name == "slow-aur"),
        "the successful backend's rows are missing: {names:?}"
    );
}

#[test]
fn corrupt_record_shards_are_not_trusted() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    refresh(&env, "available");

    let records = env.cache.join("v11/available/records");
    let shard = fs::read_dir(&records)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|e| e.to_str()) == Some("tsv"))
        .expect("a record shard");
    fs::remove_file(&shard).unwrap();

    let info = env.run(&["cache", "info", "--json"]);
    assert_success(&info);
    let json = json_array(&info);
    let available = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "available")
        .expect("available cache info");
    assert_eq!(available["coherent"], false, "{available}");
    assert_eq!(available["stale"], true, "{available}");
    assert_eq!(available["missing"], false, "{available}");

    let human = env.run(&["cache", "info"]);
    assert_success(&human);
    assert!(
        stdout(&human).contains("[incoherent]"),
        "an incoherent cache must be labelled as such:\n{}",
        stdout(&human)
    );

    let no_refresh = env.run(&["--no-refresh", "list", "--available", "--json"]);
    assert_eq!(
        no_refresh.status.code(),
        Some(2),
        "a partial cache must not answer --no-refresh:\n{}",
        stderr(&no_refresh)
    );

    let rebuilt = env.run(&["list", "--available", "--json"]);
    assert_success(&rebuilt);
    let names: Vec<String> = json_array(&rebuilt)
        .as_array()
        .unwrap()
        .iter()
        .map(|pkg| pkg["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.iter().any(|name| name == "foo"), "{names:?}");

    // A same-size, still-valid edit must also invalidate the records digest,
    // not just a deleted, truncated or invalid-UTF-8 shard.
    let shard = fs::read_dir(&records)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|e| e.to_str()) == Some("tsv"))
        .expect("a rebuilt record shard");
    let mut bytes = fs::read(&shard).unwrap();
    let version = b"1.0-1";
    let start = bytes
        .windows(version.len())
        .position(|window| window == version)
        .expect("a version field in the record");
    bytes[start + version.len() - 1] = b'2';
    fs::write(&shard, bytes).unwrap();

    let no_refresh = env.run(&["--no-refresh", "list", "--available", "--json"]);
    assert_eq!(no_refresh.status.code(), Some(2), "{}", stderr(&no_refresh));
    let rebuilt = env.run(&["list", "--available", "--json"]);
    assert_success(&rebuilt);
    let names: Vec<String> = json_array(&rebuilt)
        .as_array()
        .unwrap()
        .iter()
        .map(|pkg| pkg["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.iter().any(|name| name == "foo"), "{names:?}");
}

#[test]
fn preserved_failed_stat_keeps_its_error() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
        ("FZPM_NO_SUDO", "1"),
    ];
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&primed);

    let failing = env.script("paru-fail", "#!/bin/sh\necho 'aur offline' >&2\nexit 4\n");
    let no_home = env.dir.path().join("no-home");
    let refresh_envs = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", failing.to_str().unwrap()),
        ("FZPM_NO_SUDO", "1"),
        ("HOME", no_home.to_str().unwrap()),
    ];
    let failed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &refresh_envs,
    );
    assert_success(&failed);

    // A filtered refresh cannot rebuild AUR, but it must not replace the real
    // failure with a neutral preservation note.
    let filtered = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "cache",
            "refresh",
            "--mode",
            "available",
            "--json",
        ],
        &refresh_envs,
    );
    assert_success(&filtered);
    let info = env.run_with_env(&["cache", "info", "--json"], &refresh_envs);
    assert_success(&info);
    let json = json_array(&info);
    let available = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "available")
        .expect("available cache info");
    let aur_stat = available["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stat| stat["backend"] == "aur")
        .expect("preserved AUR statistic");
    assert_eq!(aur_stat["preserved"], true, "{aur_stat}");
    assert!(
        aur_stat["error"]
            .as_str()
            .is_some_and(|error| error.contains("aur offline")),
        "the preserved statistic lost its real error: {aur_stat}"
    );
}

#[test]
fn dry_run_does_not_refresh_the_cache() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    refresh(&env, "available");
    let meta_path = env.cache.join("v11/available/meta.json");
    let before = fs::read(&meta_path).unwrap();
    env.clear_log();

    let output = env.run(&["--dry-run", "cache", "refresh", "--mode", "available"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(stderr(&output).contains("--dry-run"), "{}", stderr(&output));
    assert!(
        env.log_contents().is_empty(),
        "a dry run executed a package manager:\n{}",
        env.log_contents()
    );
    assert_eq!(
        fs::read(&meta_path).unwrap(),
        before,
        "a dry run rewrote the cache metadata"
    );

    for args in [
        &["--dry-run", "list", "--available", "--refresh"][..],
        &["--dry-run", "search", "foo", "--refresh"][..],
    ] {
        let output = env.run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            stderr(&output).contains("--dry-run"),
            "{args:?}: {}",
            stderr(&output)
        );
    }
}

#[test]
fn json_flag_after_separator_and_clap_errors_stay_human() {
    let env = TestEnv::new();
    env.pacman_script();

    // A positional after `--` is not the --json flag.
    let output = env.run(&["list", "--", "--json"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        stdout(&output).is_empty(),
        "human mode must not emit JSON: {}",
        stdout(&output)
    );
    assert!(stderr(&output).contains("--json"), "{}", stderr(&output));

    // A real --json clap error is one clean JSON object with no usage dump or
    // hidden command in the machine field.
    let clap = env.run(&["--json", "--bogus"]);
    assert_eq!(clap.status.code(), Some(2), "{}", stderr(&clap));
    let json = json_array(&clap);
    let message = json["error"].as_str().unwrap();
    assert!(!message.contains('\n'), "{json}");
    assert!(!message.contains("__preview"), "{json}");
    assert_eq!(json["success"], false, "{json}");

    let version = env.run(&["--json", "--version"]);
    assert_success(&version);
    let json = json_array(&version);
    assert!(
        json["version"]
            .as_str()
            .is_some_and(|value| !value.is_empty()),
        "{json}"
    );
}

#[test]
fn invalid_backend_environment_and_unavailable_full_upgrade_are_reported() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    refresh(&env, "available");

    let invalid = env.run_with_env(&["list"], &[("FZPM_BACKENDS", "nope")]);
    assert_eq!(invalid.status.code(), Some(2), "{}", stderr(&invalid));
    assert!(
        stderr(&invalid).contains("unknown backend 'nope'"),
        "{}",
        stderr(&invalid)
    );

    let missing = env.dir.path().join("missing-flatpak");
    let output = env.run_with_env(
        &["--yes", "--dry-run", "update", "--all"],
        &[
            ("FZPM_BACKENDS", "pacman,flatpak"),
            ("FZPM_FLATPAK_CMD", missing.to_str().unwrap()),
        ],
    );
    assert_success(&output);
    assert!(
        stderr(&output).contains("flatpak backend was requested but is not available"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn apt_failure_with_empty_stderr_still_names_the_command() {
    let env = TestEnv::new();
    let apt_get = env.script("apt-get", "#!/bin/sh\nexit 0\n");
    let apt = env.script("apt", "#!/bin/sh\nexit 9\n");
    let lists = env.dir.path().join("apt-lists");
    fs::create_dir_all(&lists).unwrap();
    let status = env.dir.path().join("dpkg-status");
    fs::write(&status, "").unwrap();
    let extra = [
        ("FZPM_BACKENDS", "apt"),
        ("FZPM_APT_GET", apt_get.to_str().unwrap()),
        ("FZPM_APT_LIST", apt.to_str().unwrap()),
        ("FZPM_APT_LISTS", lists.to_str().unwrap()),
        ("FZPM_DPKG_STATUS", status.to_str().unwrap()),
    ];
    let output = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &extra,
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let err = stderr(&output);
    assert!(
        err.contains("list") && err.contains("failed") && !err.contains("apt: \n"),
        "an empty apt stderr must still name the failed command:\n{err}"
    );
}

#[test]
fn declined_json_result_is_a_successful_no_op() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");
    refresh(&env, "updates");

    let declined = pty_run(&env, "--json update foo", "n\n");
    assert_eq!(declined.status.code(), Some(0), "{}", stderr(&declined));
    let line = stdout(&declined)
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with('{'))
        .expect("a JSON result line")
        .to_string();
    let json: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(json["accepted"], false, "{json}");
    assert_eq!(json["success"], true, "{json}");
    assert_eq!(json["exit_code"], 0, "{json}");
    assert_eq!(json["message"], "Update declined. Nothing was changed.");
}

#[test]
fn missing_cache_subcommand_is_named_in_json() {
    let env = TestEnv::new();
    let output = env.run(&["--json", "cache"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let json = json_array(&output);
    assert!(
        json["error"]
            .as_str()
            .is_some_and(|error| error.contains("requires a subcommand")),
        "{json}"
    );
}

#[test]
fn cache_info_for_an_unavailable_backend_is_not_a_fresh_empty_view() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak",
        "#!/bin/sh\ncase \"$1\" in\n  remote-ls) printf 'org.example.App\\tExample\\t1.0\\tflathub\\tstable\\tx86_64\\n' ;;\n  list) printf 'org.example.App\\tExample\\t1.0\\tflathub\\tuser\\tstable\\tx86_64\\n' ;;\nesac\nexit 0\n",
    );
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &[
            ("FZPM_BACKENDS", "flatpak"),
            ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
        ],
    );
    assert_success(&primed);

    let missing = env.dir.path().join("missing-apt");
    let output = env.run_with_env(
        &["--backend", "apt", "--json", "cache", "info"],
        &[
            ("FZPM_APT_GET", missing.to_str().unwrap()),
            ("FZPM_APT_LIST", missing.to_str().unwrap()),
            ("FZPM_APT_LISTS", missing.to_str().unwrap()),
            ("FZPM_DPKG_STATUS", missing.to_str().unwrap()),
        ],
    );
    assert_success(&output);
    let json = json_array(&output);
    let available = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "available")
        .expect("available cache info");
    assert_eq!(available["missing"], true, "{available}");
    assert_eq!(available["stale"], true, "{available}");
    assert_eq!(available["count"], 0, "{available}");
    assert_eq!(
        available["updated_at"],
        serde_json::Value::Null,
        "{available}"
    );
    assert!(
        available["backends"].as_array().unwrap().is_empty(),
        "{available}"
    );
    assert!(
        stderr(&output).contains("apt backend was requested but is not available"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn picker_warns_when_a_non_empty_view_is_stale() {
    let env = TestEnv::new();
    env.pacman_script();
    env.checkupdates_script("0");
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");
    let primed = env.run(&["cache", "refresh", "--mode", "updates", "--json"]);
    assert_success(&primed);

    // The next rootless refresh cannot produce a fresh scratch database, so
    // the picker's non-empty list is stale even though it still has rows.
    env.script(
        "checkupdates",
        "#!/bin/sh\necho 'checkupdates offline' >&2\nexit 7\n",
    );
    let fzf = fake_fzf(&env, "#!/bin/sh\ncat >/dev/null\nsleep 1.5\nexit 1\n");
    let picker = env.run_with_env(&["update"], &[("FZPM_FZF_CMD", fzf.to_str().unwrap())]);
    assert_eq!(picker.status.code(), Some(130), "{}", stderr(&picker));
    assert!(
        stderr(&picker).contains("metadata that was not refreshed"),
        "a stale non-empty picker view must warn:\n{}",
        stderr(&picker)
    );
}

#[test]
fn flatpak_ignored_columns_without_a_header_fail_closed() {
    let env = TestEnv::new();
    // The compatibility response ignores --columns, prints no header (as when
    // stdout is a pipe), and has no JSON support. The default remote-ls order
    // must not be mistaken for the requested columns.
    let flatpak = env.script(
        "flatpak-columns-ignored",
        "#!/bin/sh\ncase \"$1\" in\n  remote-ls) printf 'Jan\\tai.jan.Jan\\t0.8.8\\tstable\\tx86_64\\tflathub\\n' ;;\nesac\nexit 0\n",
    );
    let output = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &[
            ("FZPM_BACKENDS", "flatpak"),
            ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("do not match the requested columns"),
        "a misparsed column layout must not become a fresh list:\n{}",
        stderr(&output)
    );
}

#[test]
fn cache_modes_and_backend_lists_ignore_empty_and_space_padded_parts() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    let output = env.run(&[
        "cache",
        "refresh",
        "--mode",
        " available , updates ",
        "--json",
    ]);
    assert_success(&output);
    let output = env.run(&["--backend", " pacman , ", "cache", "path"]);
    assert_success(&output);
}

#[test]
fn dry_run_json_commands_are_marked_as_planned() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    let output = env.run(&["--yes", "--json", "--dry-run", "install", "foo"]);
    assert_success(&output);
    let json = json_array(&output);
    let command = &json["commands"][0];
    assert_eq!(command["planned"], true, "{json}");
    assert_eq!(command["success"], false, "{json}");
}

#[test]
fn dry_run_cancellation_keeps_the_dry_run_flag() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    refresh(&env, "available");
    let fzf = fake_fzf(&env, "#!/bin/sh\ncat >/dev/null\nexit 130\n");
    let output = env.run_with_env(
        &["--dry-run", "--json", "install"],
        &[("FZPM_FZF_CMD", fzf.to_str().unwrap())],
    );
    assert_eq!(output.status.code(), Some(130), "{}", stderr(&output));
    let json = json_array(&output);
    assert_eq!(json["dry_run"], true, "{json}");
    assert_eq!(json["exit_code"], 130, "{json}");
}

#[test]
fn dry_run_empty_update_view_is_not_reported_as_current() {
    let env = TestEnv::new();
    env.pacman_script();
    env.checkupdates_script("2");
    env.add_sync("extra", "foo", "1.0-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    let primed = env.run(&["cache", "refresh", "--mode", "updates", "--json"]);
    assert_success(&primed);

    // A fresh empty view is a completed no-op, but the dry run is explicit
    // that it did not check the network for new updates.
    let output = env.run(&["--dry-run", "--json", "update"]);
    assert_success(&output);
    let json = json_array(&output);
    assert_eq!(json["message"], "No updates available.", "{json}");
    assert!(
        stderr(&output).contains("--dry-run does not check for new updates"),
        "{}",
        stderr(&output)
    );

    // Once an action makes the empty snapshot stale, a dry run cannot present
    // it as current.
    let bumped = env.run(&["--no-refresh", "--yes", "install", "pacman:ghost"]);
    assert_success(&bumped);
    let stale = env.run(&["--dry-run", "--json", "update"]);
    assert_eq!(stale.status.code(), Some(2), "{}", stderr(&stale));
    assert!(
        stderr(&stale).contains("empty and stale"),
        "{}",
        stderr(&stale)
    );
}

#[test]
fn flatpak_removal_and_updates_target_the_selected_branch() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak-branches",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --columns=installation "*)
        printf 'system\n'
        ;;
      *" --app --json "*)
        printf '[{"application_id":"org.example.App","name":"Example","version":"2.0","origin":"flathub","installation":"system","branch":"beta","arch":"x86_64"},{"application_id":"org.example.App","name":"Example","version":"1.0","origin":"flathub","installation":"system","branch":"stable","arch":"x86_64"}]'
        ;;
    esac
    ;;
  remote-ls)
    case " $* " in
      *" --updates "*)
        printf '[{"application_id":"org.example.App","name":"Example","version":"1.1","origin":"flathub","branch":"stable","arch":"x86_64"}]'
        ;;
      *" --json "*)
        printf '[{"application_id":"org.example.App","name":"Example","version":"1.1","origin":"flathub","branch":"stable","arch":"x86_64"}]'
        ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let installed = env.run_with_env(
        &["cache", "refresh", "--mode", "installed", "--json"],
        &envs,
    );
    assert_success(&installed);

    let ambiguous = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "remove",
            "org.example.App",
        ],
        &envs,
    );
    assert_eq!(ambiguous.status.code(), Some(2), "{}", stderr(&ambiguous));
    assert!(
        stderr(&ambiguous).contains("use a full app/arch/branch ref"),
        "an ambiguous app id must not silently pick a branch:\n{}",
        stderr(&ambiguous)
    );

    let dry = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "remove",
            "flatpak:org.example.App/x86_64/beta",
        ],
        &envs,
    );
    assert_success(&dry);
    assert!(
        stdout(&dry).contains("org.example.App/x86_64/beta"),
        "removal must target the selected installed ref:\n{}",
        stdout(&dry)
    );

    let both_refs = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "remove",
            "flatpak:org.example.App/x86_64/stable",
            "flatpak:org.example.App/x86_64/beta",
        ],
        &envs,
    );
    assert_success(&both_refs);
    let text = stdout(&both_refs);
    assert!(
        text.contains("org.example.App/x86_64/stable")
            && text.contains("org.example.App/x86_64/beta"),
        "two explicitly requested refs must not collapse into one:\n{text}"
    );
    assert!(
        text.contains("(system, stable)") && text.contains("(system, beta)"),
        "the confirmation table must distinguish installed refs:\n{text}"
    );

    let missing_ref = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "remove",
            "flatpak:org.example.App/x86_64/nightly",
        ],
        &envs,
    );
    assert_eq!(
        missing_ref.status.code(),
        Some(2),
        "{}",
        stderr(&missing_ref)
    );
    assert!(
        stderr(&missing_ref).contains("is not in the installed cache"),
        "an unknown full ref must not fall back to an unknown system scope:\n{}",
        stderr(&missing_ref)
    );

    let canonical_unknown = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "remove",
            "app/org.example.App/x86_64/nightly",
        ],
        &envs,
    );
    assert_eq!(
        canonical_unknown.status.code(),
        Some(2),
        "{}",
        stderr(&canonical_unknown)
    );
    assert!(
        stderr(&canonical_unknown).contains("is not in the installed cache"),
        "{}",
        stderr(&canonical_unknown)
    );

    let install_ref = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "install",
            "org.example.App/x86_64/stable",
        ],
        &envs,
    );
    assert_eq!(
        install_ref.status.code(),
        Some(2),
        "{}",
        stderr(&install_ref)
    );
    assert!(
        stderr(&install_ref).contains("fzpm resolves flatpak installs from a bare app ID"),
        "{}",
        stderr(&install_ref)
    );

    let runtime_ref = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "remove",
            "runtime/org.example.App/x86_64/stable",
        ],
        &envs,
    );
    assert_eq!(
        runtime_ref.status.code(),
        Some(2),
        "{}",
        stderr(&runtime_ref)
    );
    assert!(
        stderr(&runtime_ref).contains("Flatpak runtime ref"),
        "{}",
        stderr(&runtime_ref)
    );

    let runtime_install = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "install",
            "runtime/org.example.App/x86_64/stable",
        ],
        &envs,
    );
    assert_eq!(
        runtime_install.status.code(),
        Some(2),
        "{}",
        stderr(&runtime_install)
    );
    assert!(
        stderr(&runtime_install).contains("cannot manage runtime refs"),
        "{}",
        stderr(&runtime_install)
    );

    let updates = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &envs);
    assert_success(&updates);
    let list = env.run_with_env(&["--no-refresh", "list", "--updates", "--json"], &envs);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(
        json.as_array().unwrap().len(),
        1,
        "only the installed branch with a remote update may appear: {json}"
    );
    assert_eq!(
        json[0]["key"],
        "flatpak:flathub:system:org.example.App:stable:x86_64"
    );
}

#[test]
fn pacman_status_one_with_stderr_is_not_no_updates() {
    let env = TestEnv::new();
    env.script(
        "pacman",
        "#!/bin/sh\ncase \"$1\" in\n  -Slq) exit 0 ;;\n  -Qu) echo 'failed to connect to mirror' >&2; exit 1 ;;\nesac\nexit 0\n",
    );
    env.checkupdates_script("0");
    let output = env.run(&["cache", "refresh", "--mode", "updates", "--json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let err = stderr(&output);
    assert!(
        err.contains("-Qu failed") && err.contains("failed to connect to mirror"),
        "a status-1 pacman failure must not become an empty update answer:\n{err}"
    );
}

#[test]
fn dry_run_without_a_backend_names_the_real_cause() {
    let env = TestEnv::new();
    let missing = env.dir.path().join("missing-flatpak");
    let output = env.run_with_env(
        &["--dry-run", "list"],
        &[
            ("FZPM_BACKENDS", "flatpak"),
            ("FZPM_FLATPAK_CMD", missing.to_str().unwrap()),
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("no enabled package manager backend"),
        "{}",
        stderr(&output)
    );
    assert!(
        !stderr(&output).contains("cache refresh --mode"),
        "a dry run must not recommend a refresh that cannot run:\n{}",
        stderr(&output)
    );
}

#[test]
fn action_failure_reports_the_exit_code() {
    let env = TestEnv::new();
    env.script(
        "pacman",
        "#!/bin/sh\ncase \"$1\" in\n  -S) exit 3 ;;\n  -Sy) exit 0 ;;\n  -Slq) exit 0 ;;\nesac\nexit 0\n",
    );
    let output = env.run(&["--yes", "install", "pacman:ghost"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("pacman command failed (exit code 3)"),
        "a silent command failure must carry its status:\n{}",
        stderr(&output)
    );
}

#[test]
fn preview_reports_a_partial_failure_even_with_stdout() {
    let env = TestEnv::new();
    env.script(
        "pacman",
        "#!/bin/sh\ncase \"$1\" in\n  -Slq) echo foo ;;\n  -Sii) echo 'partial stanza'; exit 3 ;;\nesac\nexit 0\n",
    );
    let refreshed = env.run(&["cache", "refresh", "--mode", "available", "--json"]);
    assert_success(&refreshed);
    let listed = env.run(&["--no-refresh", "list", "--available", "--json"]);
    assert_success(&listed);
    let json = json_array(&listed);
    let key = json[0]["key"].as_str().unwrap();
    let preview = env.run(&["__preview", key]);
    assert_success(&preview);
    let text = stdout(&preview);
    assert!(text.contains("partial stanza"), "{text}");
    assert!(
        text.contains("failed (exit status: 3)"),
        "partial output must still disclose the failure:\n{text}"
    );
}

#[test]
fn cache_subcommand_error_is_stable_when_the_flag_comes_after_it() {
    let env = TestEnv::new();
    let output = env.run(&["cache", "--json"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let json = json_array(&output);
    assert!(
        json["error"]
            .as_str()
            .is_some_and(|error| error.contains("requires a subcommand")),
        "{json}"
    );

    let value = env.run(&["--json", "--backend", "cache"]);
    assert_eq!(value.status.code(), Some(2), "{}", stderr(&value));
    let json = json_array(&value);
    assert!(
        !json["error"]
            .as_str()
            .is_some_and(|error| error.contains("`fzpm cache`")),
        "a backend value named cache is not the cache subcommand: {json}"
    );
}

#[test]
fn human_dry_run_says_nothing_was_executed() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    let output = env.run(&["--yes", "--dry-run", "install", "foo"]);
    assert_success(&output);
    assert!(
        stdout(&output).contains("Dry run: no commands were executed."),
        "{}",
        stdout(&output)
    );
}

#[test]
fn flatpak_architecture_name_does_not_resolve_to_an_app() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak-arch-name",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --columns=installation "*)
        printf 'system\n'
        ;;
      *" --app --json "*)
        printf '[{"application_id":"org.example.App","name":"Example","version":"1.0","origin":"flathub","installation":"system","branch":"stable","arch":"x86_64"}]'
        ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "installed", "--json"],
        &envs,
    );
    assert_success(&refreshed);
    let output = env.run_with_env(
        &["--no-refresh", "--yes", "--dry-run", "remove", "x86_64"],
        &envs,
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        !stderr(&output).contains("org.example.App")
            && !stdout(&output).contains("org.example.App"),
        "an architecture name must not resolve to a Flatpak app:\n{}{}",
        stdout(&output),
        stderr(&output)
    );
}

#[test]
fn same_size_record_corruption_fails_closed() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    refresh(&env, "available");
    let records = env.cache.join("v11/available/records");
    let shard = fs::read_dir(&records)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|e| e.to_str()) == Some("tsv"))
        .expect("a record shard");
    let text = fs::read_to_string(&shard).unwrap();
    let mut fields: Vec<&str> = text.trim_end().split('\t').collect();
    assert_eq!(fields[1], "foo");
    fields[1] = "boo";
    fs::write(&shard, format!("{}\n", fields.join("\t"))).unwrap();

    let output = env.run(&["--no-refresh", "--yes", "--dry-run", "install", "foo"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        text.contains("missing or corrupt") && !text.contains("-- foo"),
        "a corrupted record must fail closed instead of planning an action:\n{text}"
    );

    let pinned = env.run(&[
        "--no-refresh",
        "--yes",
        "--dry-run",
        "install",
        "pacman:foo",
    ]);
    assert_eq!(pinned.status.code(), Some(2), "{}", stderr(&pinned));
    assert!(
        stderr(&pinned).contains("missing or corrupt"),
        "a pinned request must also fail closed on a corrupt record:\n{}",
        stderr(&pinned)
    );
}

#[test]
fn partial_action_spawn_error_still_invalidates_the_cache() {
    let env = TestEnv::new();
    env.script(
        "pacman",
        "#!/bin/sh\ncase \"$1\" in\n  -Sy) rm -f \"$0\"; exit 0 ;;\n  -Slq) exit 0 ;;\n  -Sii) exit 0 ;;\nesac\nexit 0\n",
    );
    let generation = env.cache.join("v11/generation");
    let before = fs::read_to_string(&generation).unwrap_or_default();
    let output = env.run(&["--yes", "install", "pacman:ghost"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let after = fs::read_to_string(&generation).unwrap_or_default();
    assert!(
        !after.is_empty() && after != before,
        "a partially executed action must invalidate the cache"
    );
}

#[test]
fn raw_shard_layout_corruption_is_not_coherent() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    refresh(&env, "available");
    let records = env.cache.join("v11/available/records");
    let shard = fs::read_dir(&records)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|e| e.to_str()) == Some("tsv"))
        .expect("a record shard");
    let mut bytes = fs::read(&shard).unwrap();
    let last = bytes.len() - 1;
    assert_eq!(bytes[last], b'\n');
    bytes[last] = b'\t';
    fs::write(&shard, bytes).unwrap();

    let info = env.run(&["cache", "info", "--json"]);
    assert_success(&info);
    let json = json_array(&info);
    let available = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "available")
        .expect("available cache info");
    assert_eq!(available["coherent"], false, "{available}");

    let no_refresh = env.run(&["--no-refresh", "list", "--available", "--json"]);
    assert_eq!(no_refresh.status.code(), Some(2), "{}", stderr(&no_refresh));
    let rebuilt = env.run(&["list", "--available", "--json"]);
    assert_success(&rebuilt);
}

#[test]
fn quiet_dry_run_still_shows_the_planned_commands() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    let output = env.run(&["--quiet", "--yes", "--dry-run", "install", "foo"]);
    assert_success(&output);
    let text = stdout(&output);
    assert!(
        text.contains("pacman -S --needed --noconfirm -- foo"),
        "quiet must not hide the dry-run command:\n{text}"
    );
    let clear = env.run(&["--quiet", "--dry-run", "cache", "clear"]);
    assert_success(&clear);
    assert!(
        stdout(&clear).contains("would be cleared"),
        "quiet must not hide the cache-clear result:\n{}",
        stdout(&clear)
    );
}

#[test]
fn flatpak_update_rows_must_match_the_installed_origin() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak-other-origin",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --columns=installation "*)
        printf 'system\n'
        ;;
      *" --app --json "*)
        printf '[{"application_id":"org.example.App","name":"Example","version":"1.0","origin":"flathub","installation":"system","branch":"stable","arch":"x86_64"}]'
        ;;
    esac
    ;;
  remote-ls)
    case " $* " in
      *" --updates "*)
        printf '[{"application_id":"org.example.App","name":"Example","version":"9.0","origin":"other-remote","branch":"stable","arch":"x86_64"}]'
        ;;
      *" --json "*)
        printf '[{"application_id":"org.example.App","name":"Example","version":"9.0","origin":"other-remote","branch":"stable","arch":"x86_64"}]'
        ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let updates = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &envs);
    assert_success(&updates);
    let list = env.run_with_env(&["--no-refresh", "list", "--updates", "--json"], &envs);
    assert_success(&list);
    assert!(
        json_array(&list).as_array().unwrap().is_empty(),
        "an update from another remote must not be paired with the installed ref"
    );
}

#[test]
fn pacman_status_one_with_only_a_warning_is_no_updates() {
    let env = TestEnv::new();
    env.script(
        "pacman",
        "#!/bin/sh\ncase \"$1\" in\n  -Slq) exit 0 ;;\n  -Qu) echo ':: warning: unknown directive ignored' >&2; exit 1 ;;\nesac\nexit 0\n",
    );
    env.checkupdates_script("0");
    let output = env.run(&["cache", "refresh", "--mode", "updates", "--json"]);
    assert_success(&output);
    assert_eq!(json_array(&output)["total"], 0);
    assert!(
        !stderr(&output).contains("-Qu failed"),
        "a warning-only status 1 must mean no updates:\n{}",
        stderr(&output)
    );
}

#[test]
fn refreshed_counts_match_the_deduplicated_rows() {
    let env = TestEnv::new();
    let aur = env.script(
        "paru-dupes",
        "#!/bin/sh\ncase \"$1\" in\n  -Sl) printf 'aur duplicate 1.0\\naur duplicate 1.0\\n' ;;\n  -Qua) exit 1 ;;\nesac\nexit 0\n",
    );
    let output = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &[
            ("FZPM_BACKENDS", "aur"),
            ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
        ],
    );
    assert_success(&output);
    let json = json_array(&output);
    assert_eq!(json["modes"]["available"], 1, "{json}");
    assert_eq!(json["refreshed"]["available"], 1, "{json}");
    assert_eq!(json["total"], 1, "{json}");
}

#[test]
fn failed_refresh_does_not_launder_corrupt_rows() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    refresh(&env, "available");
    let records = env.cache.join("v11/available/records");
    let shard = fs::read_dir(&records)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|e| e.to_str()) == Some("tsv"))
        .expect("a record shard");
    let text = fs::read_to_string(&shard).unwrap();
    let mut fields: Vec<&str> = text.trim_end().split('\t').collect();
    fields[1] = "boo";
    fs::write(&shard, format!("{}\n", fields.join("\t"))).unwrap();

    env.script(
        "pacman",
        "#!/bin/sh\ncase \"$1\" in\n  -Slq) echo 'list failed' >&2; exit 3 ;;\nesac\nexit 0\n",
    );
    let _ = env.run(&["cache", "refresh", "--mode", "available", "--json"]);

    let output = env.run(&["--no-refresh", "--yes", "--dry-run", "install", "foo"]);
    assert_success(&output);
    let text = stdout(&output);
    assert!(
        text.contains("-- foo") && !text.contains("boo"),
        "a failed refresh must not re-sign corrupt rows:\n{text}"
    );
}

#[test]
fn search_limit_zero_does_not_report_a_miss() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    refresh(&env, "available");
    let output = env.run(&["--no-refresh", "search", "foo", "--limit", "0", "--json"]);
    assert_success(&output);
    assert!(
        json_array(&output).as_array().unwrap().is_empty(),
        "{}",
        stdout(&output)
    );
}

#[test]
fn partial_spawn_failure_keeps_completed_json_commands() {
    let env = TestEnv::new();
    env.script(
        "pacman",
        "#!/bin/sh\ncase \"$1\" in\n  -Sy) rm -f \"$0\"; exit 0 ;;\n  -Slq) exit 0 ;;\n  -Sii) exit 0 ;;\nesac\nexit 0\n",
    );
    let output = env.run(&["--json", "--yes", "install", "pacman:ghost"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let json = json_array(&output);
    assert_eq!(json["success"], false, "{json}");
    let commands = json["commands"].as_array().unwrap();
    assert!(
        commands.iter().any(|command| command["command"]
            .as_str()
            .is_some_and(|command| command.contains("-Sy"))),
        "completed commands must survive a later spawn failure: {json}"
    );
}

#[test]
fn scratch_creation_marks_the_cache_root_for_clearing() {
    let env = TestEnv::new();
    env.pacman_script();
    env.script("checkupdates", "#!/bin/sh\nexit 7\n");
    let output = env.run(&["cache", "refresh", "--mode", "updates", "--json"]);
    let marker = env.cache.join("v11/.fzpm-cache");
    assert!(
        marker.is_file(),
        "scratch creation must mark the cache root: {}",
        stderr(&output)
    );
    let cleared = env.run(&["--json", "cache", "clear"]);
    assert_success(&cleared);
    assert!(!env.cache.join("v11").exists(), "{}", stdout(&cleared));
}

#[test]
fn flatpak_multi_remote_search_result_is_not_passed_as_one_remote() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak-multi-remote",
        r#"#!/bin/sh
case "$1" in
  remote-ls) printf 'org.example.App\tExample\t\tflathub\tstable\tx86_64\n' ;;
  search) printf 'org.example.App\tExample\t1.5\tstable\tflathub,flathub-beta\n' ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &envs,
    );
    assert_success(&refreshed);
    let dry = env.run_with_env(
        &["--yes", "--dry-run", "install", "flatpak:org.example.App"],
        &envs,
    );
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        !text.contains("flathub,flathub-beta")
            && text.contains("install -y --noninteractive org.example.App"),
        "multiple remotes must be left for Flatpak to resolve:\n{text}"
    );
}

#[test]
fn update_rejects_a_disabled_installed_flatpak_owner() {
    let env = TestEnv::new();
    env.pacman_script();
    let flatpak = env.script(
        "flatpak-disabled-owner",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --columns=installation "*)
        printf 'user\n'
        ;;
      *" --app --json "*)
        printf '[{"application_id":"org.example.App","name":"Example","version":"1.0","origin":"flathub","installation":"user","branch":"stable","arch":"x86_64"}]'
        ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let both = [
        ("FZPM_BACKENDS", "pacman,flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let installed = env.run_with_env(
        &["cache", "refresh", "--mode", "installed", "--json"],
        &both,
    );
    assert_success(&installed);

    let output = env.run_with_env(
        &[
            "--backend",
            "pacman",
            "--no-refresh",
            "--yes",
            "--dry-run",
            "update",
            "org.example.App",
        ],
        &both,
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("disabled flatpak backend"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn install_uses_an_installed_flatpak_owner_instead_of_pacman() {
    let env = TestEnv::new();
    env.pacman_script();
    let flatpak = env.script(
        "flatpak-owner",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --columns=installation "*)
        printf 'user\n'
        ;;
      *" --app --json "*)
        printf '[{"application_id":"org.example.App","name":"Example","version":"1.0","origin":"flathub","installation":"user","branch":"stable","arch":"x86_64"}]'
        ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let both = [
        ("FZPM_BACKENDS", "pacman,flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let installed = env.run_with_env(
        &["cache", "refresh", "--mode", "installed", "--json"],
        &both,
    );
    assert_success(&installed);
    let available = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &[("FZPM_BACKENDS", "pacman")],
    );
    assert_success(&available);

    let output = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "install",
            "org.example.App",
        ],
        &both,
    );
    assert_success(&output);
    let text = stdout(&output);
    assert!(
        text.contains("install -y --noninteractive org.example.App") && !text.contains("pacman -S"),
        "the installed Flatpak owner must not be handed to pacman:\n{text}"
    );
}

#[test]
fn corrupt_installed_record_does_not_fall_through_to_pacman() {
    let env = TestEnv::new();
    env.pacman_script();
    let flatpak = env.script(
        "flatpak-corrupt-owner",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --columns=installation "*)
        printf 'user\n'
        ;;
      *" --app --json "*)
        printf '[{"application_id":"org.example.App","name":"Example","version":"1.0","origin":"flathub","installation":"user","branch":"stable","arch":"x86_64"}]'
        ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let both = [
        ("FZPM_BACKENDS", "pacman,flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let installed = env.run_with_env(
        &["cache", "refresh", "--mode", "installed", "--json"],
        &both,
    );
    assert_success(&installed);
    let records = env.cache.join("v11/installed/records");
    for entry in fs::read_dir(&records).unwrap().flatten() {
        if entry.path().extension().and_then(|ext| ext.to_str()) == Some("tsv") {
            fs::write(entry.path(), b"").unwrap();
        }
    }

    let output = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "remove",
            "org.example.App",
        ],
        &both,
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        (text.contains("not in the installed cache") || text.contains("missing or corrupt"))
            && !text.contains("pacman -R"),
        "a corrupt owner record must fail closed instead of using pacman:\n{text}"
    );
}

#[test]
fn missing_installed_metadata_does_not_fall_through_to_pacman() {
    let env = TestEnv::new();
    env.pacman_script();
    let flatpak = env.script(
        "flatpak-missing-meta",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --columns=installation "*)
        printf 'user\n'
        ;;
      *" --app --json "*)
        printf '[{"application_id":"org.example.App","name":"Example","version":"1.0","origin":"flathub","installation":"user","branch":"stable","arch":"x86_64"}]'
        ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let both = [
        ("FZPM_BACKENDS", "pacman,flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let installed = env.run_with_env(
        &["cache", "refresh", "--mode", "installed", "--json"],
        &both,
    );
    assert_success(&installed);
    fs::remove_file(env.cache.join("v11/installed/meta.json")).unwrap();

    let output = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "remove",
            "org.example.App",
        ],
        &both,
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        (text.contains("cannot identify the owner") || text.contains("installed cache is stale"))
            && !text.contains("pacman -R"),
        "missing metadata must fail closed instead of using pacman:\n{text}"
    );
}

#[test]
fn available_flatpak_ownership_prevents_a_failed_installed_pass_through() {
    let env = TestEnv::new();
    env.pacman_script();
    let flatpak = env.script(
        "flatpak-available-owner",
        r#"#!/bin/sh
case "$1" in
  remote-ls)
    printf 'org.example.App\tExample\t1.0\tflathub\tstable\tx86_64\n'
    ;;
  list)
    case " $* " in
      *" --columns=installation "*)
        printf 'user\n'
        ;;
      *" --app --json "*)
        printf '[{"application_id":"org.example.App","name":"Example","version":"1.0","origin":"flathub","installation":"user","branch":"stable","arch":"x86_64"}]'
        ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let both = [
        ("FZPM_BACKENDS", "pacman,flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let available = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&available);

    let output = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "remove",
            "org.example.App",
        ],
        &both,
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        !text.contains("pacman -R"),
        "available ownership evidence must not fall through to pacman:\n{text}"
    );
}

#[test]
fn missing_installed_index_does_not_fall_through_to_pacman() {
    let env = TestEnv::new();
    env.pacman_script();
    let flatpak = env.script(
        "flatpak-missing-index",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --columns=installation "*)
        printf 'user\n'
        ;;
      *" --app --json "*)
        printf '[{"application_id":"org.example.App","name":"Example","version":"1.0","origin":"flathub","installation":"user","branch":"stable","arch":"x86_64"}]'
        ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let both = [
        ("FZPM_BACKENDS", "pacman,flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let installed = env.run_with_env(
        &["cache", "refresh", "--mode", "installed", "--json"],
        &both,
    );
    assert_success(&installed);
    fs::remove_file(env.cache.join("v11/installed/index.tsv")).unwrap();

    let output = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "remove",
            "org.example.App",
        ],
        &both,
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        (text.contains("cannot identify the owner") || text.contains("installed cache is stale"))
            && !text.contains("pacman -R"),
        "a missing index must fail closed instead of using pacman:\n{text}"
    );
}

#[test]
fn flatpak_json_queries_force_a_c_locale() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak-locale",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --app --json "*)
        if [ "${LC_ALL:-}" = C ] && [ "${LANG:-}" = C ]; then
          printf '[{"application_id":"org.example.App","name":"Example","version":"1.0","origin":"flathub","installation":"user","branch":"stable","arch":"x86_64"}]'
        else
          printf '[{"anwendungskennung":"org.example.App","name":"Example","version":"1.0","ursprung":"flathub","installation":"user","zweig":"stable","architektur":"x86_64"}]'
        fi
        ;;
      *" --columns=installation "*)
        printf 'user\n'
        ;;
      *)
        exit 1
        ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let output = env.run_with_env(
        &["cache", "refresh", "--mode", "installed", "--json"],
        &[
            ("FZPM_BACKENDS", "flatpak"),
            ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
        ],
    );
    assert_success(&output);
    assert_eq!(json_array(&output)["total"], 1, "{}", stdout(&output));
}

#[test]
fn available_installed_row_does_not_override_a_disabled_native_owner() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.script(
        "paru-mixed-owner",
        r#"#!/bin/sh
case "$1" in
  -Sl) echo "aur foo 1.0" ;;
  -Qua) exit 1 ;;
esac
exit 0
"#,
    );
    env.add_sync("extra", "foo", "1.0-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    for mode in ["installed", "available"] {
        let refreshed = env.run_with_env(&["cache", "refresh", "--mode", mode, "--json"], &both);
        assert_success(&refreshed);
    }

    let output = env.run_with_env(
        &[
            "--backend",
            "aur",
            "--no-refresh",
            "--yes",
            "--dry-run",
            "remove",
            "foo",
        ],
        &both,
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        text.contains("disabled pacman backend") && !text.contains("paru -R"),
        "an installed pacman owner must win over an available AUR row:\n{text}"
    );
}

#[test]
fn refreshed_cache_does_not_reuse_stale_ownership_evidence() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur_with_foo = env.script(
        "paru-stale-owner",
        r#"#!/bin/sh
echo "paru $*" >> "$FZPM_TEST_LOG"
case "$1" in
  -Sl) echo "aur foo 1.0" ;;
  -Qua) exit 1 ;;
esac
exit 0
"#,
    );
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur_with_foo.to_str().unwrap()),
    ];
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&primed);

    // Bump the generation so the next install refreshes the cache.
    let bumped = env.run_with_env(&["--yes", "install", "pacman:foo"], &both);
    assert_success(&bumped);

    // The AUR no longer lists the package; the refresh must replace the stale
    // ownership evidence rather than routing the name to paru.
    let aur_without_foo = env.script(
        "paru-stale-owner",
        r#"#!/bin/sh
echo "paru $*" >> "$FZPM_TEST_LOG"
case "$1" in
  -Sl) exit 0 ;;
  -Qua) exit 1 ;;
esac
exit 0
"#,
    );
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur_without_foo.to_str().unwrap()),
    ];
    env.clear_log();
    let output = env.run_with_env(&["--yes", "install", "foo"], &both);
    assert_success(&output);
    assert!(
        !env.log_contents().contains("paru -S "),
        "a stale AUR row was reused after a successful refresh:\n{}",
        env.log_contents()
    );
}

#[test]
fn resync_withdraws_the_fresh_scratch_marker() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    let scratch = env.cache.join("v11/pacman-sync");
    fs::create_dir_all(&scratch).unwrap();
    fs::write(scratch.join("fresh"), b"ok\n").unwrap();

    let checkupdates = env.script(
        "checkupdates-marker",
        r#"#!/bin/sh
if [ -e "$CHECKUPDATES_DB/fresh" ]; then
  echo "stale-marker-visible" >> "$FZPM_TEST_LOG"
  exit 3
fi
mkdir -p "$CHECKUPDATES_DB"
ln -sfn "$FZPM_TEST_DB/local" "$CHECKUPDATES_DB/local"
ln -sfn "$FZPM_TEST_DB/sync" "$CHECKUPDATES_DB/sync"
exit 2
"#,
    );
    let output = env.run_with_env(
        &["cache", "refresh", "--mode", "updates", "--json"],
        &[("FZPM_CHECKUPDATES_CMD", checkupdates.to_str().unwrap())],
    );
    assert_success(&output);
    assert!(
        !env.log_contents().contains("stale-marker-visible"),
        "a re-sync exposed the previous fresh marker:\n{}",
        env.log_contents()
    );
}

#[test]
fn corrupted_available_owner_record_fails_closed() {
    let env = TestEnv::new();
    env.pacman_script();
    let flatpak = env.script(
        "flatpak-corrupt-available",
        r#"#!/bin/sh
case "$1" in
  remote-ls)
    printf 'org.example.App\tExample\t1.0\tflathub\tstable\tx86_64\n'
    ;;
  list)
    case " $* " in
      *" --app "*) printf 'org.example.App\tExample\t\tflathub\tuser\tstable\tx86_64\n' ;;
      *" --columns=installation "*) printf 'user\n' ;;
    esac
    ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "pacman,flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &envs,
    );
    assert_success(&refreshed);

    let records = env.cache.join("v11/available/records");
    for entry in fs::read_dir(&records).unwrap().flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("tsv") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        let edited: Vec<String> = text
            .lines()
            .map(|line| {
                let mut fields: Vec<&str> = line.split('\t').collect();
                if fields.len() > 1 {
                    fields[1] = "org.example.Bpp";
                    fields.join("\t")
                } else {
                    line.to_string()
                }
            })
            .collect();
        fs::write(&path, edited.join("\n") + "\n").unwrap();
    }

    let output = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "remove",
            "org.example.App",
        ],
        &envs,
    );
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        text.contains("missing or corrupt") && !text.contains("pacman -R"),
        "corrupt available ownership evidence must fail closed:\n{text}"
    );
}

#[test]
fn flatpak_update_preview_uses_the_cached_ref_summary() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak-update-preview",
        r#"#!/bin/sh
echo "flatpak $*" >> "$FZPM_TEST_LOG"
case "$1" in
  remote-ls)
    if [ "$2" = "--app" ] && [ "$3" = "--updates" ]; then
      printf 'org.example.App\tExample\t2.0\tflathub\tstable\tx86_64\n'
    else
      printf 'org.example.App\tExample\t1.0\tflathub\tstable\tx86_64\n'
    fi
    ;;
  list)
    case " $* " in
      *" --app "*) printf 'org.example.App\tExample\t\tflathub\tuser\tstable\tx86_64\n' ;;
      *" --columns=installation "*) printf 'user\n' ;;
    esac
    ;;
  search) printf 'org.example.App\tExample\t1.0\tstable\tflathub\n' ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    for mode in ["installed", "updates"] {
        let refreshed = env.run_with_env(&["cache", "refresh", "--mode", mode, "--json"], &envs);
        assert_success(&refreshed);
    }
    let list = env.run_with_env(&["--no-refresh", "list", "--updates", "--json"], &envs);
    assert_success(&list);
    let json = json_array(&list);
    let key = json[0]["key"].as_str().expect("update key");
    env.clear_log();
    let preview = env.run_with_env(
        &["__preview", key],
        &[envs[0], envs[1], ("FZPM_PICKER_MODE", "updates")],
    );
    assert_success(&preview);
    let text = stdout(&preview);
    assert!(
        text.contains("Ref             : org.example.App/x86_64/stable"),
        "an update preview must show the installed ref:\n{text}"
    );
    assert!(
        !env.log_contents().contains("flatpak search"),
        "an update preview must not run a remote search:\n{}",
        env.log_contents()
    );
}

#[test]
fn partial_picker_selection_fails_closed() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    refresh(&env, "available");
    let list = env.run(&["--no-refresh", "list", "--available", "--json"]);
    assert_success(&list);
    let json = json_array(&list);
    let key = json[0]["key"].as_str().expect("available key");
    let fzf = env.script(
        "fzf-partial",
        &format!(
            "#!/bin/sh\ncat >/dev/null\nprintf '%s\\t%s\\n' pkg '{key}' unknown 'unknown:::key'\n"
        ),
    );
    env.clear_log();
    let output = env.run_with_env(
        &["--no-refresh", "install"],
        &[("FZPM_FZF_CMD", fzf.to_str().unwrap())],
    );
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let err = stderr(&output);
    assert!(
        err.contains("unknown:::key") && err.contains("could not be resolved from the cache"),
        "a partially unresolved selection must fail closed:\n{err}"
    );
    assert!(
        !env.log_contents().contains("pacman -S "),
        "no partial action may run:\n{}",
        env.log_contents()
    );
}

#[test]
fn retry_refresh_reloads_ownership_evidence() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur_with_foo = env.script(
        "paru-retry-owner",
        r#"#!/bin/sh
echo "paru $*" >> "$FZPM_TEST_LOG"
case "$1" in
  -Sl) echo "aur foo 1.0" ;;
  -Qua) exit 1 ;;
esac
exit 0
"#,
    );
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur_with_foo.to_str().unwrap()),
    ];
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&primed);

    // Corrupt foo's record without changing its size, so best_match fails but
    // the index still names the AUR owner and triggers the retry refresh.
    let records = env.cache.join("v11/available/records");
    for entry in fs::read_dir(&records).unwrap().flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("tsv") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        let edited: Vec<String> = text
            .lines()
            .map(|line| {
                let mut fields: Vec<&str> = line.split('\t').collect();
                if fields.first() == Some(&"aur:aur::foo") && fields.len() > 1 {
                    fields[1] = "boo";
                    fields.join("\t")
                } else {
                    line.to_string()
                }
            })
            .collect();
        fs::write(&path, edited.join("\n") + "\n").unwrap();
    }

    let aur_without_foo = env.script(
        "paru-retry-owner",
        r#"#!/bin/sh
echo "paru $*" >> "$FZPM_TEST_LOG"
case "$1" in
  -Sl) exit 0 ;;
  -Qua) exit 1 ;;
esac
exit 0
"#,
    );
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur_without_foo.to_str().unwrap()),
    ];
    env.clear_log();
    let output = env.run_with_env(&["--yes", "install", "foo"], &both);
    assert_success(&output);
    assert!(
        !env.log_contents().contains("paru -S "),
        "the retry refresh reused a stale AUR owner:\n{}",
        env.log_contents()
    );
}

#[test]
fn available_installed_flatpak_preview_runs_the_remote_search() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak-available-preview",
        r#"#!/bin/sh
echo "flatpak $*" >> "$FZPM_TEST_LOG"
case "$1" in
  remote-ls)
    printf 'org.example.App\tExample\t2.0\tflathub\tstable\tx86_64\n'
    ;;
  list)
    case " $* " in
      *" --app "*) printf 'org.example.App\tExample\t\tflathub\tuser\tstable\tx86_64\n' ;;
      *" --columns=installation "*) printf 'user\n' ;;
    esac
    ;;
  search) printf 'SEARCH-ROW\n' ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &envs,
    );
    assert_success(&refreshed);
    let list = env.run_with_env(&["--no-refresh", "list", "--available", "--json"], &envs);
    assert_success(&list);
    let json = json_array(&list);
    let key = json[0]["key"].as_str().expect("available key");
    env.clear_log();
    let preview = env.run_with_env(
        &["__preview", key],
        &[envs[0], envs[1], ("FZPM_PICKER_MODE", "available")],
    );
    assert_success(&preview);
    assert!(
        stdout(&preview).contains("SEARCH-ROW"),
        "an available installed Flatpak row must still use the remote preview:\n{}",
        stdout(&preview)
    );
    assert!(
        env.log_contents().contains("flatpak search"),
        "the available preview did not run flatpak search:\n{}",
        env.log_contents()
    );
}

#[test]
fn flatpak_install_and_remove_show_the_right_version() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak-version-preview",
        r#"#!/bin/sh
echo "flatpak $*" >> "$FZPM_TEST_LOG"
case "$1" in
  remote-ls) printf 'org.example.App\tExample\t2.0\tflathub\tstable\tx86_64\n' ;;
  list)
    case " $* " in
      *" --app "*) printf 'org.example.App\tExample\t1.0\tflathub\tuser\tstable\tx86_64\n' ;;
      *" --columns=installation "*) printf 'user\n' ;;
    esac
    ;;
  search) printf 'org.example.App\tExample\t2.0\tstable\tflathub\n' ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    for mode in ["available", "installed"] {
        let refreshed = env.run_with_env(&["cache", "refresh", "--mode", mode, "--json"], &envs);
        assert_success(&refreshed);
    }

    let install = env.run_with_env(
        &[
            "--no-refresh",
            "--yes",
            "--dry-run",
            "install",
            "org.example.App",
        ],
        &envs,
    );
    assert_success(&install);
    let table = stdout(&install);
    assert!(
        table.contains("2.0") && !table.contains(" 1.0 "),
        "the install table must show the remote candidate:\n{table}"
    );

    let list = env.run_with_env(&["--no-refresh", "list", "--installed", "--json"], &envs);
    assert_success(&list);
    let json = json_array(&list);
    let key = json[0]["key"].as_str().expect("installed key");
    let preview = env.run_with_env(
        &["__preview", key],
        &[envs[0], envs[1], ("FZPM_PICKER_MODE", "installed")],
    );
    assert_success(&preview);
    let card = stdout(&preview);
    assert!(
        card.contains("Version         : 1.0") && !card.contains("Available Version"),
        "a remove preview must not invent an available version:\n{card}"
    );
}

#[test]
fn update_of_an_available_only_package_fails_closed() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "foo");
    env.checkupdates_script("2");
    refresh(&env, "available");
    refresh(&env, "updates");
    refresh(&env, "installed");

    let output = env.run(&["--no-refresh", "--yes", "--dry-run", "update", "foo"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        text.contains("available but not installed") && !text.contains("pacman -S"),
        "an available-only package must not be installed by update:\n{text}"
    );

    for action in ["update", "remove"] {
        let pinned = env.run(&["--no-refresh", "--yes", "--dry-run", action, "pacman:foo"]);
        assert_eq!(pinned.status.code(), Some(2), "{}", stderr(&pinned));
        let text = format!("{}{}", stdout(&pinned), stderr(&pinned));
        assert!(
            text.contains("available but not installed") && !text.contains("pacman -S"),
            "a pinned available-only package must not be {action}d:\n{text}"
        );
    }

    let missing = TestEnv::new();
    missing.pacman_script();
    missing.add_sync("extra", "foo", "1.0-1", "foo");
    missing.checkupdates_script("2");
    refresh(&missing, "available");
    refresh(&missing, "updates");
    let output = missing.run(&["--no-refresh", "--yes", "--dry-run", "update", "foo"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("installed cache is missing or stale"),
        "a missing installed cache must not be reported as available-only:\n{}",
        stderr(&output)
    );
}

#[test]
fn dry_run_cache_clear_validates_the_cache_root() {
    let env = TestEnv::new();
    fs::remove_dir_all(&env.cache).unwrap();
    fs::write(&env.cache, b"not a directory").unwrap();
    let output = env.run(&["--dry-run", "cache", "clear", "--json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stdout(&output));
    assert!(
        stderr(&output).contains("not a directory"),
        "a dry run must report the same invalid root as a real clear:\n{}",
        stderr(&output)
    );
}

#[test]
fn empty_flatpak_update_view_names_runtime_updates() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak-runtime-message",
        "#!/bin/sh\ncase \"$1\" in list|remote-ls) exit 0 ;; esac\nexit 0\n",
    );
    let envs = [
        ("FZPM_BACKENDS", "flatpak"),
        ("FZPM_FLATPAK_CMD", flatpak.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &envs);
    assert_success(&refreshed);
    let empty = env.run_with_env(&["--no-refresh", "--json", "update"], &envs);
    assert_success(&empty);
    let result = json_array(&empty);
    let message = result["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("runtime updates") && message.contains("update --all"),
        "an empty Flatpak application update view must mention runtime updates: {result}"
    );
}

#[test]
fn pacman_installed_rows_report_their_installed_version() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_installed("foo", "1.2.3-1", "foo");
    refresh(&env, "installed");
    let list = env.run(&["--no-refresh", "list", "--installed", "--json"]);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json[0]["installed_version"], "1.2.3-1", "{json}");
}
