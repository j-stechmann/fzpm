// SPDX-License-Identifier: GPL-2.0-only

use super::*;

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
fn model_status_labels_and_display_variants() {
    use fzpm::model::{BackendId, Package, Status};

    let mut pkg = Package::new(BackendId::Pacman, "custom", "", "thing", "1");
    pkg.description = "a custom thing".into();
    assert_eq!(pkg.source_label(), "custom");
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
    assert_eq!(BackendId::parse("custom"), None);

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
fn dry_run_resolves_manager_details_for_the_summary() {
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
    let confirm = [("FZPM_CONFIRM", "1")];
    let dry = env.run_with_env(&["--dry-run", "update", "foo"], &confirm);
    assert_success(&dry);
    let text = stdout(&dry);
    // Update rows come from the update cache: the manager's old/new versions
    // and the source already recorded during the refresh. A `pacman -Si` per
    // update would make large selections crawl.
    assert!(
        text.contains("The following 1 package will be updated:")
            && text
                .lines()
                .any(|line| line == "  foo  0.9-1 → 1.0-1  [extra]")
            && !text.contains("BACKEND")
            && !text.contains("PACKAGE"),
        "the confirmation summary must use the compact one-row format:\n{text}"
    );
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
    let install = install_env.run_with_env(&["--dry-run", "install", "foo", "bar"], &confirm);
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
    let confirm_envs = [
        ("FZPM_BACKENDS", envs[0].1),
        ("FZPM_FLATPAK_CMD", envs[1].1),
        ("FZPM_CONFIRM", "1"),
    ];
    let dry = flatpak_env.run_with_env(
        &["--dry-run", "install", "flatpak:org.example.App"],
        &confirm_envs,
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
