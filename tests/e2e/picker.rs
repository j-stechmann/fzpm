// SPDX-License-Identifier: GPL-2.0-only

use super::*;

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
    let text = pty_hold(&env, "--hold cache path", None, "x");
    assert!(text.contains("Press any key to close."), "{text}");
}

#[test]
fn pty_hold_ignores_keys_typed_before_the_prompt() {
    if !has_program("script") {
        eprintln!("skipping: `script` is not available for the pty test");
        return;
    }
    let env = TestEnv::new();
    env.pacman_script();
    // Refresh slowly enough that the `x` typed at launch is already in the pty
    // input queue long before fzpm reaches the hold prompt.
    env.script(
        "checkupdates",
        r#"#!/bin/sh
echo "checkupdates $*" >> "$FZPM_TEST_LOG"
sleep 0.3
mkdir -p "$CHECKUPDATES_DB"
ln -sfn "$FZPM_TEST_DB/local" "$CHECKUPDATES_DB/local"
ln -sfn "$FZPM_TEST_DB/sync" "$CHECKUPDATES_DB/sync"
exit 2
"#,
    );
    // The `x` is queued while the refresh runs and must be discarded, so only
    // the `q` written after the prompt closes the window.
    let text = pty_hold(&env, "--hold cache refresh --mode updates", Some("x"), "q");
    assert!(text.contains("Press any key to close."), "{text}");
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
