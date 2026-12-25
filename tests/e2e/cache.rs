// SPDX-License-Identifier: GPL-2.0-only

use super::*;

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
    // metadata itself.
    let all = env.run(&["--yes", "--no-refresh", "update", "--all"]);
    assert_success(&all);
    assert!(
        stdout(&all).contains("==> pacman") && stdout(&all).contains("Full upgrade complete."),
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

    let card = env.run_with_env(&["__preview", "__all__"], &envs);
    assert_success(&card);
    let card_text = stdout(&card);
    assert!(
        card_text.contains("may be out of date")
            && card_text.contains("No current cached package updates."),
        "the ALL card must warn about skipped metadata:\n{card_text}"
    );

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

    // A successful action invalidates the update rows, so the summary must not
    // show them. The lead-in must not claim there were no cached rows: the rows
    // still exist, they are merely stale.
    let bumped = env.run(&["--yes", "install", "pacman:foo"]);
    assert_success(&bumped);
    let dry = env.run_with_env(&["--dry-run", "update", "--all"], &[("FZPM_CONFIRM", "1")]);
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
        "the stale update summary must not be shown:\n{text}"
    );
    assert!(
        stderr(&dry).contains("stale"),
        "the full upgrade must explain why the cached rows are missing:\n{}",
        stderr(&dry)
    );
    let card = env.run_with_env(&["__preview", "__all__"], &[("FZPM_BACKENDS", "pacman")]);
    assert_success(&card);
    let card_text = stdout(&card);
    assert!(
        !card_text.contains("1.0 → 1.1")
            && card_text.contains("cached update list is stale")
            && card_text.contains("No current cached package updates."),
        "the ALL card must not present stale update rows as current:\n{card_text}"
    );
}

#[test]
fn all_card_warns_when_the_update_cache_is_unusable() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_update("foo", "1.0-1", "1.1-1");
    refresh(&env, "updates");

    let records = env.cache.join("v11/updates/records");
    let shard = fs::read_dir(&records)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().and_then(|e| e.to_str()) == Some("tsv"))
        .expect("an update record shard");
    fs::remove_file(&shard).unwrap();

    let card = env.run_with_env(&["__preview", "__all__"], &[("FZPM_BACKENDS", "pacman")]);
    assert_success(&card);
    let text = stdout(&card);
    assert!(
        text.contains("cached update list is unusable or incomplete")
            && !text.contains("1.0 → 1.1")
            && text.contains("No current cached package updates."),
        "the ALL card must warn about an unusable cache instead of hiding it:\n{text}"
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
        ("FZPM_CONFIRM", "1"),
    ];
    let refreshed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &both);
    assert_success(&refreshed);

    env.script("paru", "#!/bin/sh\necho 'aur offline'\nexit 4\n");
    let failed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &both);
    assert_success(&failed);
    assert_eq!(json_array(&failed)["stale"]["updates"], true);

    // The AUR refresh failed, but pacman's update row is still known and must
    // be shown in the confirmation summary.
    let dry = env.run_with_env(&["--dry-run", "update", "--all"], &both);
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        text.contains("Starting a full upgrade")
            && text.contains("foo")
            && text.contains("1.0-1 → 1.1-1"),
        "the full-upgrade summary hid a successful backend's cached update:\n{text}"
    );
    assert!(
        stderr(&dry).contains("incomplete"),
        "the action must say that the cached update list is incomplete:\n{}",
        stderr(&dry)
    );

    let card = env.run_with_env(&["__preview", "__all__"], &both);
    assert_success(&card);
    let card_text = stdout(&card);
    assert!(
        card_text.contains("cached update list is incomplete")
            && card_text.contains("Cached packages to update (1):")
            && card_text.contains("foo")
            && card_text.contains("1.0-1 → 1.1-1"),
        "the ALL card must warn about the incomplete cache and keep the fresh rows:\n{card_text}"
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
        ("FZPM_CONFIRM", "1"),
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

    let dry = env.run_with_env(&["--dry-run", "update", "--all"], &both);
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        text.contains("Starting a full upgrade")
            && text.contains("foo")
            && text.contains("1.0-1 → 1.1-1"),
        "the summary lost the successfully refreshed backend's row:\n{text}"
    );
    assert!(
        stderr(&dry).contains("incomplete"),
        "the action must warn when a visible backend has no current statistics:\n{}",
        stderr(&dry)
    );

    let card = env.run_with_env(&["__preview", "__all__"], &both);
    assert_success(&card);
    let card_text = stdout(&card);
    assert!(
        card_text.contains("cached update list is incomplete")
            && card_text.contains("Cached packages to update (1):")
            && card_text.contains("foo")
            && !card_text.contains("slow-aur"),
        "the ALL card must warn about the unrefreshed backend and hide its rows:\n{card_text}"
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
    env.add_sync("extra", "foo", "1.1-1", "foo");
    env.add_installed("foo", "1.0-1", "foo");
    env.add_installed("slow-aur", "1.0-1", "AUR package");
    env.add_update("foo", "1.0-1", "1.1-1");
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

    let hidden_confirm = [hidden[0], hidden[1], ("FZPM_CONFIRM", "1")];
    let dry = env.run_with_env(&["--dry-run", "update", "--all"], &hidden_confirm);
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        text.contains("Starting a full upgrade")
            && text.contains("foo")
            && !text.contains("slow-aur"),
        "the full-upgrade summary showed a row from an unavailable backend:\n{text}"
    );
    assert!(text.contains("pacman -Syu --noconfirm"), "{text}");
}

#[test]
fn full_upgrade_summary_hides_disabled_backends() {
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

    let confirm = [both[0], both[1], ("FZPM_CONFIRM", "1")];
    let dry = env.run_with_env(
        &["--backend", "pacman", "--dry-run", "update", "--all"],
        &confirm,
    );
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        text.contains("Starting a full upgrade")
            && text.contains("foo")
            && !text.contains("slow-aur"),
        "the full-upgrade summary showed a disabled AUR row:\n{text}"
    );
    assert!(text.contains("pacman -Syu --noconfirm"), "{text}");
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
