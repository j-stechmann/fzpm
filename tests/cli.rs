// SPDX-License-Identifier: GPL-2.0-only

mod common;

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::*;

fn refresh(env: &TestEnv, mode: &str) -> String {
    let output = env.run(&["cache", "refresh", "--mode", mode, "--json"]);
    assert_success(&output);
    stdout(&output)
}

fn snapshot_files(env: &TestEnv) -> Vec<std::path::PathBuf> {
    let mut snapshots = Vec::new();
    let dir = env.cache.join("v11");
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("snapshot-") && name.ends_with(".tsv") {
                snapshots.push(entry.path());
            }
        }
    }
    snapshots
}

#[test]
fn pacman_names_and_variants_come_from_the_manager() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync_deps(
        "core",
        "neovim",
        "0.10-1",
        "Fork of Vim (core build)",
        &["glibc", "libuv"],
    );
    env.add_sync("extra", "neovim", "0.11-1", "Fork of Vim (extra build)");
    env.add_sync("extra", "foo", "2.0-1", "A test package named foo");

    let refreshed = refresh(&env, "available");
    assert!(refreshed.contains("\"available\":2"), "{refreshed}");

    let list = env.run(&["list", "--available", "--json"]);
    assert_success(&list);
    let json = json_array(&list);
    let grouped = by_name(&json);
    let neovim = grouped.get("neovim").expect("neovim entry");
    assert_eq!(
        neovim.len(),
        1,
        "pacman package names are the identity; no repo rows: {json}"
    );
    assert_eq!(neovim[0]["repo"], "");
    assert_eq!(neovim[0]["version"], "");
    // Two repositories name the same package; the first repository in sorted
    // order (`core`) supplies the metadata, even though `extra` is newer.
    let human = env.run(&["list", "--available"]);
    assert_success(&human);
    let text = stdout(&human);
    assert!(text.contains("Fork of Vim (core build)"), "{text}");
    assert!(!text.contains("Fork of Vim (extra build)"), "{text}");

    let preview = env.run(&["__preview", "pacman:::neovim"]);
    assert_success(&preview);
    let text = stdout(&preview);
    assert!(text.contains("Name            : neovim"), "{text}");
    assert!(text.contains("Depends On      : glibc"), "{text}");
    assert!(text.contains("fake pacman stanza"), "{text}");

    let installed_preview = env.run_with_env(
        &["__preview", "pacman:::neovim"],
        &[("FZPM_PICKER_MODE", "installed")],
    );
    assert_success(&installed_preview);
    let installed_text = stdout(&installed_preview);
    assert!(
        installed_text.contains("Installed Size  : 1.00 MiB"),
        "{installed_text}"
    );

    let dry = env.run(&["--yes", "--dry-run", "install", "neovim"]);
    assert_success(&dry);
    assert!(
        stdout(&dry).contains("pacman -S --needed --noconfirm -- neovim"),
        "{}",
        stdout(&dry)
    );

    let description_only = env.run(&["search", "--json", "package"]);
    assert_eq!(description_only.status.code(), Some(1));
    let repo_only = env.run(&["search", "--json", "core"]);
    assert_eq!(repo_only.status.code(), Some(1));

    let search = env.run(&["search", "--json", "foo"]);
    assert_success(&search);
    assert_eq!(json_array(&search).as_array().unwrap().len(), 1);
}

#[test]
fn aur_list_is_used_as_given() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.script(
        "paru",
        r#"#!/bin/sh
echo "paru $*" >> "$FZPM_TEST_LOG"
case "$1" in
  -Sl) printf 'aur foo 1.0\naur aur-only 1.0\n' ;;
  -Qua) exit 1 ;;
  -Siia) printf 'Name : %s\nVersion : 1.0\n' "$2" ;;
esac
exit 0
"#,
    );
    env.add_sync("extra", "foo", "1.0-1", "Repository foo");

    let backends = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &backends,
    );
    assert_success(&refreshed);
    let list = env.run_with_env(
        &["--no-refresh", "list", "--available", "--json"],
        &backends,
    );
    assert_success(&list);
    let json = json_array(&list);
    let grouped = by_name(&json);
    assert_eq!(grouped.get("foo").map(|v| v.len()), Some(2), "{json}");
    let backends_for_foo: Vec<&str> = grouped["foo"]
        .iter()
        .map(|p| p["backend"].as_str().unwrap())
        .collect();
    assert!(backends_for_foo.contains(&"pacman"));
    assert!(backends_for_foo.contains(&"aur"));
    assert_eq!(grouped.get("aur-only").map(|v| v.len()), Some(1), "{json}");

    let forced = env.run_with_env(&["--yes", "--dry-run", "install", "aur:foo"], &backends);
    assert_success(&forced);
    assert!(
        stdout(&forced).contains("paru -S --refresh --sudoloop --aur --needed --noconfirm -- foo"),
        "stdout:\n{}",
        stdout(&forced)
    );

    env.clear_log();
    let preview = env.run_with_env(&["__preview", "aur:aur::aur-only"], &backends);
    assert_success(&preview);
    let text = stdout(&preview);
    assert!(text.contains("Name : aur-only"), "{text}");
    assert!(
        env.log_contents().contains("paru -Siia aur-only"),
        "the AUR preview must use the helper's own stanza: {}",
        env.log_contents()
    );
}

#[test]
fn updates_come_from_pacman_qu() {
    let env = TestEnv::new();
    env.pacman_script();
    // Provide the rootless fresh-metadata path so an empty update snapshot is
    // genuinely current rather than a skipped-sudo result.
    env.checkupdates_script("2");
    env.add_installed("foo", "1.0-1", "Installed foo");
    env.add_sync("extra", "foo", "2.0-1", "Foo from extra");

    refresh(&env, "updates");
    let list = env.run(&["list", "--updates", "--json"]);
    assert_success(&list);
    assert_eq!(
        json_array(&list).as_array().unwrap().len(),
        0,
        "no update is listed when pacman -Qu reports none"
    );

    env.clear_log();
    let all = env.run(&["--yes", "update", "--all"]);
    assert_success(&all);
    assert!(
        stdout(&all).contains("==> pacman")
            && !stdout(&all).contains("Running a full upgrade so the package managers"),
        "non-confirming actions must show the command without the selection summary:\n{}",
        stdout(&all)
    );
    let log = env.log_contents();
    assert!(
        log.contains("pacman -Syu --noconfirm"),
        "ALL must still run the full upgrade when the cache is empty:\n{log}"
    );
    assert!(
        !log.contains("checkupdates") && !log.contains("pacman -Qu"),
        "update --all must not rebuild the update cache before a sysupgrade:\n{log}"
    );

    // The manager's answer wins: -Qu says 1.1-1 even though the sync DB has
    // 2.0-1. The cache/backend must not second-guess it.
    env.add_update("foo", "1.0-1", "1.1-1");
    refresh(&env, "updates");
    let list = env.run(&["list", "--updates", "--json"]);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json.as_array().unwrap().len(), 1, "{json}");
    assert_eq!(json[0]["version"], "1.1-1");
    assert_eq!(json[0]["status"], "update:1.0-1");

    env.clear_log();
    let specific = env.run(&["--yes", "update", "foo"]);
    assert_success(&specific);
    assert!(
        env.log_contents()
            .contains("pacman -S --needed --noconfirm -- foo"),
        "log:\n{}",
        env.log_contents()
    );
}

#[test]
fn checkupdates_supplies_fresh_updates_and_scratch_db() {
    let env = TestEnv::new();
    env.pacman_script();
    env.checkupdates_script("0");
    env.add_installed("foo", "1.0-1", "Installed foo");
    env.add_sync("extra", "foo", "1.1-1", "Foo from extra");
    env.add_update("foo", "1.0-1", "1.1-1");

    refresh(&env, "updates");
    let list = env.run(&["list", "--updates", "--json"]);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json.as_array().unwrap().len(), 1, "{json}");
    assert_eq!(json[0]["version"], "1.1-1");

    let log = env.log_contents();
    assert!(log.contains("checkupdates --nocolor"), "log:\n{log}");
    assert!(log.contains("pacman -Qu --dbpath"), "log:\n{log}");

    let info = env.run(&["cache", "info", "--json"]);
    assert_success(&info);
    let info = json_array(&info);
    let updates = info
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "updates")
        .unwrap();
    let pacman = updates["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|backend| backend["backend"] == "pacman")
        .unwrap();
    assert!(
        pacman["note"]
            .as_str()
            .unwrap_or_default()
            .contains("fresh via checkupdates"),
        "{pacman}"
    );
}

#[test]
fn checkupdates_exit_two_means_no_updates() {
    let env = TestEnv::new();
    env.pacman_script();
    env.checkupdates_script("2");
    env.add_installed("foo", "1.0-1", "Installed foo");
    env.add_sync("extra", "foo", "2.0-1", "Foo from extra");

    refresh(&env, "updates");
    let list = env.run(&["list", "--updates", "--json"]);
    assert_success(&list);
    assert_eq!(json_array(&list).as_array().unwrap().len(), 0);

    let info = env.run(&["cache", "info", "--json"]);
    let info = json_array(&info);
    let updates = info
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "updates")
        .unwrap();
    let pacman = updates["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|backend| backend["backend"] == "pacman")
        .unwrap();
    assert!(
        pacman["note"]
            .as_str()
            .unwrap_or_default()
            .contains("no updates (fresh via checkupdates)"),
        "{pacman}"
    );
}

#[test]
fn failed_checkupdates_falls_back_to_local_qu() {
    let env = TestEnv::new();
    env.pacman_script();
    env.checkupdates_script("1");
    env.add_installed("foo", "1.0-1", "Installed foo");
    env.add_sync("extra", "foo", "1.1-1", "Foo from extra");
    env.add_update("foo", "1.0-1", "1.1-1");

    refresh(&env, "updates");
    let list = env.run(&["list", "--updates", "--json"]);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json.as_array().unwrap().len(), 1, "{json}");
    assert_eq!(json[0]["version"], "1.1-1");

    let log = env.log_contents();
    assert!(log.contains("checkupdates --nocolor"), "log:\n{log}");
    assert!(log.contains("pacman -Qu"), "log:\n{log}");
    assert!(!log.contains("pacman -Qu --dbpath"), "log:\n{log}");
}

#[test]
fn checkupdates_refreshes_the_available_cache_from_the_scratch_db() {
    let env = TestEnv::new();
    env.pacman_script();
    env.checkupdates_script("0");
    env.add_sync("extra", "foo", "2.0-1", "Fresh foo");

    refresh(&env, "available");
    let list = env.run(&["list", "--available", "--json"]);
    assert_success(&list);
    assert_eq!(json_array(&list).as_array().unwrap().len(), 1);
    assert!(
        env.log_contents().contains("pacman -Slq --dbpath"),
        "the available cache must read pacman's fresh scratch DB:\n{}",
        env.log_contents()
    );
}

#[test]
fn automatic_refresh_does_not_ask_for_sudo() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_installed("foo", "1.0-1", "Installed foo");
    env.add_update("foo", "1.0-1", "1.1-1");

    // No cache and no --refresh: this is an implicit rebuild.
    let output = env.run(&["list", "--updates", "--json"]);
    assert_success(&output);
    let text = stderr(&output);
    assert!(
        text.contains("FZPM_NO_SUDO"),
        "the automatic refresh must name the disabled-sudo blocker:\n{text}"
    );
    let log = env.log_contents();
    assert!(!log.contains("sudo -n true"), "log:\n{log}");
    assert!(!log.contains("pacman -Sy"), "log:\n{log}");
    assert!(log.contains("pacman -Qu"), "log:\n{log}");
}

#[test]
fn explicit_refresh_asks_for_sudo_when_checkupdates_is_missing() {
    let env = TestEnv::new();
    env.pacman_script();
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
    env.add_update("foo", "1.0-1", "1.1-1");

    let output = env.run_with_env(
        &["cache", "refresh", "--mode", "updates", "--json"],
        &[("FZPM_NO_SUDO", "")],
    );
    assert_success(&output);
    let log = env.log_contents();
    assert!(log.contains("sudo -n true"), "log:\n{log}");
    assert!(
        log.contains("sudo --") && log.contains("pacman -Sy"),
        "explicit refresh must sync pacman with sudo:\n{log}"
    );
}

#[test]
fn install_dry_run_then_execute() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "neovim", "0.11-1", "Fork of Vim");

    refresh(&env, "available");
    env.clear_log();

    let dry = env.run(&["--yes", "--dry-run", "install", "neovim"]);
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        text.contains("pacman -S --needed --noconfirm -- neovim"),
        "dry run output:\n{text}"
    );
    assert!(
        env.log_contents().is_empty(),
        "dry run must not invoke pacman: {}",
        env.log_contents()
    );

    let run = env.run(&["--yes", "install", "neovim"]);
    assert_success(&run);
    let log = env.log_contents();
    assert!(
        log.contains("pacman -S --needed --noconfirm -- neovim"),
        "log:\n{log}"
    );
    assert!(stdout(&run).contains("Installation complete"));
}

#[test]
fn actions_proceed_without_confirmation_by_default() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "neovim", "0.11-1", "Fork of Vim");
    refresh(&env, "available");
    env.clear_log();

    let output = env
        .command()
        .args(["install", "neovim"])
        .env_remove("FZPM_CONFIRM")
        .stdin(Stdio::null())
        .output()
        .expect("run fzpm");
    assert_success(&output);
    assert!(
        !stdout(&output).contains("Proceed with installation?")
            && !stdout(&output).contains("The following 1 package will be installed:"),
        "the default must not prompt or print a selection summary:\n{}",
        stdout(&output)
    );
    assert!(
        env.log_contents()
            .contains("pacman -S --needed --noconfirm -- neovim"),
        "log:\n{}",
        env.log_contents()
    );
}

#[test]
fn fzpm_confirm_requires_yes_without_a_terminal() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "neovim", "0.11-1", "Fork of Vim");
    refresh(&env, "available");
    env.clear_log();

    let output = env.run_with_env(&["install", "neovim"], &[("FZPM_CONFIRM", "1")]);
    assert_eq!(output.status.code(), Some(2), "stderr: {}", stderr(&output));
    assert!(
        stderr(&output).contains("pass --yes"),
        "stderr:\n{}",
        stderr(&output)
    );
    assert!(
        stderr(&output).contains("FZPM_CONFIRM"),
        "stderr:\n{}",
        stderr(&output)
    );
    assert!(env.log_contents().is_empty());

    let forced = env.run_with_env(&["--yes", "install", "neovim"], &[("FZPM_CONFIRM", "1")]);
    assert_success(&forced);
    assert!(
        env.log_contents()
            .contains("pacman -S --needed --noconfirm -- neovim"),
        "--yes must skip the configured prompt:\n{}",
        env.log_contents()
    );
    assert!(
        !stdout(&forced).contains("The following 1 package will be installed:"),
        "--yes must skip the confirmation selection summary:\n{}",
        stdout(&forced)
    );
}

#[test]
fn accept_without_prompt_in_a_terminal() {
    if !has_program("script") {
        eprintln!("skipping: `script` is not available for the pty test");
        return;
    }
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "neovim", "0.11-1", "Fork of Vim");
    refresh(&env, "available");
    env.clear_log();

    let exe = env!("CARGO_BIN_EXE_fzpm");
    let mut command = Command::new("script");
    command
        .arg("-qec")
        .arg(format!("{exe} install neovim"))
        .arg("/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    env.apply_env(&mut command);
    let mut child = command.spawn().expect("spawn script");
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("wait for script");
    assert_success(&output);
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        text.contains("Installation complete"),
        "a terminal run must install without a prompt:\n{text}"
    );
    assert!(
        env.log_contents()
            .contains("pacman -S --needed --noconfirm -- neovim"),
        "log:\n{}",
        env.log_contents()
    );
}

#[test]
fn decline_with_a_terminal_aborts() {
    if !has_program("script") {
        eprintln!("skipping: `script` is not available for the pty test");
        return;
    }
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "neovim", "0.11-1", "Fork of Vim");
    refresh(&env, "available");
    env.clear_log();

    let exe = env!("CARGO_BIN_EXE_fzpm");
    let mut command = Command::new("script");
    command
        .arg("-qec")
        .arg(format!("{exe} install neovim"))
        .arg("/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    env.apply_env(&mut command);
    command.env("FZPM_CONFIRM", "1");
    let mut child = command.spawn().expect("spawn script");
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(b"n\n")
        .unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("wait for script");
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        text.contains("Installation declined"),
        "pty output:\n{text}"
    );
    assert!(
        env.log_contents().is_empty(),
        "declining must not invoke pacman: {}",
        env.log_contents()
    );
}

#[test]
fn remove_executes_pacman_without_prompts() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_installed("foo", "1.0-1", "Installed test package");
    refresh(&env, "installed");

    let dry = env.run(&["--yes", "--dry-run", "remove", "--no-autoremove", "foo"]);
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        text.contains("pacman -R --noconfirm -- foo") && !text.contains("pacman -Rs"),
        "--no-autoremove must keep the old removal behavior:\n{text}"
    );

    env.clear_log();
    let output = env.run(&["--yes", "remove", "foo"]);
    assert_success(&output);
    let log = env.log_contents();
    assert!(log.contains("pacman -Rs --noconfirm -- foo"), "log:\n{log}");
    assert!(
        stdout(&output).contains("Pass --no-autoremove"),
        "the confirmation must disclose dependency removal:\n{}",
        stdout(&output)
    );
    assert!(stdout(&output).contains("Removal complete"));
}

#[test]
fn only_updatable_packages_are_listed_and_update_works() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_installed("foo", "1.0-1", "Outdated package");
    env.add_installed("bar", "1.0-1", "Up to date package");
    env.add_sync("extra", "foo", "1.1-1", "Outdated package");
    env.add_sync("extra", "bar", "1.0-1", "Up to date package");
    env.add_update("foo", "1.0-1", "1.1-1");

    refresh(&env, "updates");
    let list = env.run(&["list", "--updates", "--json"]);
    assert_success(&list);
    let json = json_array(&list);
    let names: Vec<&str> = json
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["foo"], "updates: {json}");
    assert_eq!(json[0]["status"], "update:1.0-1");

    env.clear_log();
    let specific = env.run(&["--yes", "update", "foo"]);
    assert_success(&specific);
    assert!(
        env.log_contents()
            .contains("pacman -S --needed --noconfirm -- foo"),
        "log:\n{}",
        env.log_contents()
    );

    // `name:arch` is an apt qualifier, not a pacman name. A cached pacman
    // base row must not make it look installed or hand it to pacman.
    refresh(&env, "installed");
    env.clear_log();
    let qualified = env.run(&["--dry-run", "update", "foo:amd64"]);
    assert_eq!(
        qualified.status.code(),
        Some(2),
        "stderr: {}",
        stderr(&qualified)
    );
    assert!(
        stderr(&qualified).contains("not installed"),
        "stderr: {}",
        stderr(&qualified)
    );
    assert!(
        env.log_contents().is_empty(),
        "a pacman base row must not be planned for an apt qualifier: {}",
        env.log_contents()
    );

    env.clear_log();
    let all = env.run(&["--yes", "update", "--all"]);
    assert_success(&all);
    assert!(
        env.log_contents().contains("pacman -Syu --noconfirm"),
        "log:\n{}",
        env.log_contents()
    );
}

#[test]
fn picker_launches_instantly_and_streams_late_results() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.fake_fzf_script();
    env.add_sync("extra", "neovim", "0.11-1", "Fork of Vim");

    // Prime the cache with the fast backend only, as a previous run would.
    let primed = env.run(&[
        "cache",
        "refresh",
        "--mode",
        "available",
        "--backend",
        "pacman",
        "--json",
    ]);
    assert_success(&primed);
    env.clear_log();

    let input_path = env.dir.path().join("fzf-input.tsv");
    let timing_path = env.dir.path().join("fzf-timing.txt");
    fs::write(&input_path, "").unwrap();
    fs::write(&timing_path, "").unwrap();
    let start = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();

    let output = env.run_with_env(
        &["--yes", "install"],
        &[
            ("FZPM_BACKENDS", "pacman,aur"),
            ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
            ("FZPM_FZF_CMD", env.bin.join("fake-fzf").to_str().unwrap()),
            ("FZPM_TEST_SELECT", "pacman:::neovim aur:aur::slow-aur"),
            ("FZPM_TEST_INPUT", input_path.to_str().unwrap()),
            ("FZPM_TEST_TIMING", timing_path.to_str().unwrap()),
        ],
    );
    assert_success(&output);

    let log = env.log_contents();
    assert!(
        log.contains("pacman -S --needed --noconfirm -- neovim"),
        "log:\n{log}"
    );
    assert!(
        log.contains("paru -S --refresh --sudoloop --aur --needed --noconfirm -- slow-aur"),
        "log:\n{log}"
    );
    assert!(
        log.contains("--nth=1")
            && log.contains("--tiebreak=begin,index")
            && log.contains("--with-nth=1")
            && log.contains("__preview {2}"),
        "fzf must show/search only the name and preview field 2: {log}"
    );
    assert!(
        log.contains("--preview-window=down:50%:wrap")
            && log.contains(
                "--preview-label=alt-p: toggle preview, alt-j/k/u/d: scroll, tab: multi-select"
            )
            && log.contains("--preview-label-pos=bottom")
            && log.contains("--bind=alt-p:toggle-preview")
            && log.contains("--bind=alt-k:preview-up,alt-j:preview-down"),
        "fzf must use the omarchy picker layout: {log}"
    );
    assert!(
        !log.contains("--color")
            && !log.contains("--header")
            && !log.contains("--prompt")
            && !log.contains("--height")
            && !log.contains("--layout")
            && !log.contains("--border")
            && !log.contains("--info"),
        "fzf must inherit colors and chrome from the terminal/fzf theme: {log}"
    );
    assert!(
        log.contains("--listen=") && log.contains("--id-nth=-1"),
        "the picker must expose a reload endpoint so stale rows can be dropped: {log}"
    );

    let input = fs::read_to_string(&input_path).unwrap();
    let lines: Vec<&str> = input.lines().collect();
    assert!(lines.iter().any(|l| l.ends_with("\tpacman:::neovim")));
    let first_fields: Vec<&str> = lines[0].split('\t').collect();
    assert_eq!(
        first_fields.len(),
        2,
        "index lines must be name/key: {:?}",
        lines[0]
    );
    assert_eq!(first_fields[0], "neovim");
    assert_eq!(first_fields[1], "pacman:::neovim");
    let slow_index = lines
        .iter()
        .position(|l| l.ends_with("\taur:aur::slow-aur"))
        .expect("streamed AUR entry");
    let timings = read_timing(&timing_path);
    if timings.len() != lines.len() {
        panic!(
            "timing/input mismatch: timings={:?}\ninput lines={:#?}\ntiming file={:?}\ninput file={:?}",
            timings,
            lines,
            fs::read_to_string(&timing_path),
            fs::read_to_string(&input_path)
        );
    }

    let first_ns = timings[0].0;
    let slow_ns = timings[slow_index].0;
    let first_elapsed_ms = (first_ns - start) / 1_000_000;
    let slow_elapsed_ms = (slow_ns - start) / 1_000_000;
    eprintln!(
        "picker evidence: cached entry displayed after {}ms, streamed AUR entry after {}ms",
        first_elapsed_ms, slow_elapsed_ms
    );
    assert!(
        first_elapsed_ms < 800,
        "cached list should appear instantly, took {first_elapsed_ms}ms"
    );
    assert!(
        slow_elapsed_ms >= 900,
        "AUR entry should stream in after the slow backend, arrived after {slow_elapsed_ms}ms"
    );

    // The live refresh must have persisted the streamed entry for next time.
    let cached = env.run_with_env(
        &["--no-refresh", "list", "--available", "--json"],
        &[
            ("FZPM_BACKENDS", "pacman,aur"),
            ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
        ],
    );
    assert_success(&cached);
    let json = json_array(&cached);
    let names: Vec<&str> = json
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"slow-aur"), "cache after streaming: {json}");
    assert!(
        snapshot_files(&env).is_empty(),
        "an unchanged list must not trigger a reload"
    );
}

#[test]
fn successful_action_marks_caches_stale() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "A package");
    refresh(&env, "available");

    let info = env.run(&["cache", "info", "--json"]);
    assert_success(&info);
    let json = json_array(&info);
    let available = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "available")
        .expect("available cache info");
    assert_eq!(available["stale"], false, "{json}");

    let install = env.run(&["--yes", "install", "foo"]);
    assert_success(&install);

    // A stale cache is still authoritative enough to resolve an explicit name
    // without asking for a refresh; --no-refresh must not turn it into a
    // pass-through warning.
    let stale_install = env.run(&["--no-refresh", "--yes", "install", "foo"]);
    assert_success(&stale_install);
    assert!(
        !stderr(&stale_install).contains("passing it directly"),
        "a stale cache lost its index entries:\n{}",
        stderr(&stale_install)
    );

    let info = env.run(&["cache", "info", "--json"]);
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
        "a successful action must mark the cache stale: {json}"
    );

    // --no-refresh keeps honouring the stale snapshot without touching the
    // manager, so scripts can opt out deliberately.
    env.clear_log();
    let stale = env.run(&["--no-refresh", "list", "--available", "--json"]);
    assert_success(&stale);
    assert!(
        !env.log_contents().contains("pacman -Slq"),
        "--no-refresh must not rebuild the cache:\n{}",
        env.log_contents()
    );

    // A plain list sees the stale generation and rebuilds before answering.
    env.clear_log();
    let list = env.run(&["list", "--available", "--json"]);
    assert_success(&list);
    assert!(
        env.log_contents().contains("pacman -Slq"),
        "a stale cache must be rebuilt by list:\n{}",
        env.log_contents()
    );

    let info = env.run(&["cache", "info", "--json"]);
    assert_success(&info);
    let json = json_array(&info);
    let available = json
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "available")
        .expect("available cache info");
    assert_eq!(available["stale"], false, "{json}");
}

#[test]
fn picker_filters_disabled_rows_and_preserves_their_cache() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
    env.fake_fzf_script();
    env.add_sync("extra", "neovim", "0.11-1", "Fork of Vim");

    // Prime the cache with both backends, as an earlier run would have done.
    let both = [
        ("FZPM_BACKENDS", "pacman,aur"),
        ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
    ];
    let primed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &both,
    );
    assert_success(&primed);

    // Now run with only pacman enabled. The disabled AUR row must never reach
    // fzf, so no reload snapshot is needed, and the background refresh must
    // not erase the AUR rows from the shared cache.
    let input_path = env.dir.path().join("fzf-input.tsv");
    fs::write(&input_path, "").unwrap();
    let snapshot_copy = env.dir.path().join("snapshot-copy.tsv");
    let output = env.run_with_env(
        &["--yes", "install"],
        &[
            ("FZPM_BACKENDS", "pacman"),
            ("FZPM_FZF_CMD", env.bin.join("fake-fzf").to_str().unwrap()),
            ("FZPM_TEST_SELECT", "pacman:::neovim"),
            ("FZPM_TEST_INPUT", input_path.to_str().unwrap()),
            ("FZPM_TEST_SNAPSHOT", snapshot_copy.to_str().unwrap()),
        ],
    );
    assert_success(&output);

    let listed = fs::read_to_string(&input_path).unwrap();
    assert!(
        listed.contains("neovim"),
        "the enabled row must be listed: {listed}"
    );
    assert!(
        !listed.contains("slow-aur"),
        "the picker listed a disabled row: {listed}"
    );
    assert!(
        !snapshot_copy.exists(),
        "the initial list already matched the fresh view; no reload was needed"
    );
    assert!(
        snapshot_files(&env).is_empty(),
        "the picker must remove its own snapshot after exiting"
    );

    let cached = env.run_with_env(&["--no-refresh", "list", "--available", "--json"], &both);
    assert_success(&cached);
    let names: Vec<String> = json_array(&cached)
        .as_array()
        .unwrap()
        .iter()
        .map(|pkg| pkg["name"].as_str().unwrap().to_string())
        .collect();
    assert!(
        names.iter().any(|name| name == "slow-aur"),
        "the filtered refresh erased disabled-backend rows: {names:?}"
    );
}

#[test]
fn picker_reload_drops_all_marker_when_updates_disappear() {
    let env = TestEnv::new();
    env.pacman_script();
    env.fake_fzf_script();
    env.add_installed("foo", "1.0-1", "Outdated package");
    env.add_sync("extra", "foo", "1.1-1", "Outdated package");
    env.add_update("foo", "1.0-1", "1.1-1");
    refresh(&env, "updates");

    // The next refresh is fresh and reports no updates, as after the package
    // was upgraded in another terminal. The cached row is stale, so neither
    // it nor the synthetic ALL entry may survive the reload.
    env.checkupdates_script("2");
    env.clear_updates();

    let input_path = env.dir.path().join("fzf-input.tsv");
    let snapshot_copy = env.dir.path().join("snapshot-copy.tsv");
    let output = env.run_with_env(
        &["--yes", "update"],
        &[
            ("FZPM_FZF_CMD", env.bin.join("fake-fzf").to_str().unwrap()),
            ("FZPM_TEST_SELECT", "nothing"),
            ("FZPM_TEST_INPUT", input_path.to_str().unwrap()),
            ("FZPM_TEST_SNAPSHOT", snapshot_copy.to_str().unwrap()),
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(130),
        "stdout:\n{}\nstderr:\n{}",
        stdout(&output),
        stderr(&output)
    );

    let contents =
        fs::read_to_string(&snapshot_copy).expect("fake fzf captured the reload snapshot");
    assert!(
        !contents.lines().any(|line| line.ends_with("\t__all__")),
        "ALL must disappear when no updates remain: {contents}"
    );
    assert!(
        contents.trim().is_empty(),
        "the reloaded list must be empty: {contents}"
    );
    assert!(
        snapshot_files(&env).is_empty(),
        "the picker must remove its own snapshot after exiting"
    );
}

#[test]
fn cache_info_and_path() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "A package");
    refresh(&env, "available");

    let path = env.run(&["cache", "path"]);
    assert_success(&path);
    assert!(
        stdout(&path)
            .trim()
            .starts_with(env.cache.to_str().unwrap())
    );

    let info = env.run(&["cache", "info", "--json"]);
    assert_success(&info);
    let json = json_array(&info);
    assert_eq!(json.as_array().unwrap().len(), 3);
    let available = json
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["mode"] == "available")
        .unwrap();
    assert_eq!(available["count"], 1);
}

#[test]
fn json_install_result_and_sudo_command_shape() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "foo", "1.0-1", "A package");
    refresh(&env, "available");
    env.clear_log();

    let output = env.run(&["--yes", "--json", "install", "foo"]);
    assert_success(&output);
    let json = json_array(&output);
    assert_eq!(json["command"], "install");
    assert_eq!(json["accepted"], true);
    assert_eq!(json["success"], true);
    assert_eq!(json["packages"][0]["name"], "foo");
    let commands = json["commands"].as_array().expect("commands");
    assert!(
        commands
            .iter()
            .any(|command| command["command"].as_str().unwrap().ends_with("pacman -Sy")),
        "installing must refresh the real database first: {json}"
    );
    assert!(
        commands.iter().any(|command| command["command"]
            .as_str()
            .unwrap()
            .ends_with("pacman -S --needed --noconfirm -- foo")),
        "{}",
        json["commands"]
    );
}

#[test]
fn unknown_backend_is_a_usage_error() {
    let env = TestEnv::new();
    let output = env.run(&["--backend", "nope", "list"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("unknown backend"));
}

#[test]
fn update_picker_all_option_updates_everything() {
    let env = TestEnv::new();
    env.pacman_script();
    env.fake_fzf_script();
    env.add_installed("foo", "1.0-1", "Outdated package");
    env.add_sync("extra", "foo", "1.1-1", "Outdated package");
    env.add_update("foo", "1.0-1", "1.1-1");
    refresh(&env, "updates");
    env.clear_log();

    let input_path = env.dir.path().join("fzf-input.tsv");
    let timing_path = env.dir.path().join("fzf-timing.txt");
    let output = env.run_with_env(
        &["--yes", "update"],
        &[
            ("FZPM_FZF_CMD", env.bin.join("fake-fzf").to_str().unwrap()),
            ("FZPM_TEST_SELECT", "__all__"),
            ("FZPM_TEST_INPUT", input_path.to_str().unwrap()),
            ("FZPM_TEST_TIMING", timing_path.to_str().unwrap()),
        ],
    );
    assert_success(&output);
    let input = fs::read_to_string(&input_path).unwrap();
    assert!(
        input.lines().any(|l| l.ends_with("\t__all__")),
        "ALL marker missing from picker input:\n{input}"
    );
    assert!(
        env.log_contents().contains("pacman -Syu --noconfirm"),
        "log:\n{}",
        env.log_contents()
    );
}

#[test]
fn no_updates_exits_cleanly_without_a_picker() {
    let env = TestEnv::new();
    env.pacman_script();
    // A fresh rootless checkupdates path avoids a skipped sudo metadata
    // refresh; this test is about a genuinely current empty update view.
    env.checkupdates_script("2");
    env.add_installed("foo", "1.0-1", "Up to date package");
    env.add_sync("extra", "foo", "1.0-1", "Up to date package");
    env.fake_fzf_script();

    let output = env.run_with_env(
        &["--yes", "update"],
        &[
            ("FZPM_FZF_CMD", env.bin.join("fake-fzf").to_str().unwrap()),
            ("FZPM_TEST_SELECT", "nothing"),
            (
                "FZPM_TEST_INPUT",
                env.dir.path().join("in").to_str().unwrap(),
            ),
            (
                "FZPM_TEST_TIMING",
                env.dir.path().join("tm").to_str().unwrap(),
            ),
        ],
    );
    assert_success(&output);
    assert!(
        stdout(&output).contains("No updates available."),
        "{}",
        stdout(&output)
    );
    assert!(
        !stdout(&output).contains("Nothing to do."),
        "the empty update flow printed a second, redundant completion message:\n{}",
        stdout(&output)
    );
    let log = env.log_contents();
    assert!(
        !log.contains("pacman -S ") && !log.contains("pacman -Sy") && !log.contains("pacman -Syu"),
        "checking for updates must not run an action:\n{log}"
    );
}

#[test]
fn update_positional_all_is_supported() {
    let env = TestEnv::new();
    env.pacman_script();
    env.add_installed("foo", "1.0-1", "Outdated");
    env.add_sync("extra", "foo", "1.1-1", "Outdated");
    env.add_update("foo", "1.0-1", "1.1-1");
    refresh(&env, "updates");
    env.clear_log();

    let output = env.run(&["--yes", "update", "all"]);
    assert_success(&output);
    assert!(
        env.log_contents().contains("pacman -Syu --noconfirm"),
        "log:\n{}",
        env.log_contents()
    );
}

#[test]
fn sudo_is_requested_once_and_used_for_root_backends() {
    let env = TestEnv::new();
    env.pacman_script();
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
    env.add_sync("extra", "foo", "1.0-1", "A package");
    refresh(&env, "available");
    env.clear_log();

    let output = env.run_with_env(&["--yes", "install", "foo"], &[("FZPM_NO_SUDO", "")]);
    assert_success(&output);
    let log = env.log_contents();
    assert!(
        log.contains("sudo -n true"),
        "preauth must check sudo:\n{log}"
    );
    assert!(
        log.contains("sudo --") && log.contains("pacman -S --needed --noconfirm -- foo"),
        "sudo must wrap the pacman command:\n{log}"
    );
}

#[test]
fn aur_helper_gets_auth_but_is_not_run_through_sudo() {
    let env = TestEnv::new();
    env.pacman_script();
    let aur = env.aur_script();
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
    env.add_sync("extra", "foo", "1.0-1", "A package");
    refresh(&env, "available");
    env.clear_log();

    let output = env.run_with_env(
        &["--yes", "install", "aur:slow-aur"],
        &[
            ("FZPM_BACKENDS", "pacman,aur"),
            ("FZPM_AUR_HELPER", aur.to_str().unwrap()),
            ("FZPM_NO_SUDO", ""),
        ],
    );
    assert_success(&output);
    let log = env.log_contents();
    assert!(log.contains("sudo -n true"), "AUR needs sudo auth:\n{log}");
    assert!(
        log.contains("paru -S --refresh --sudoloop --aur --needed --noconfirm -- slow-aur"),
        "paru must run as the user:\n{log}"
    );
    assert!(
        !log.contains("sudo -- paru"),
        "paru must never be wrapped in sudo:\n{log}"
    );
}

#[test]
fn accept_with_a_terminal_runs_the_action() {
    if !has_program("script") {
        eprintln!("skipping: `script` is not available for the pty test");
        return;
    }
    let env = TestEnv::new();
    env.pacman_script();
    env.add_sync("extra", "neovim", "0.11-1", "Fork of Vim");
    refresh(&env, "available");
    env.clear_log();

    let exe = env!("CARGO_BIN_EXE_fzpm");
    let mut command = Command::new("script");
    command
        .arg("-qec")
        .arg(format!("{exe} install neovim"))
        .arg("/dev/null")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    env.apply_env(&mut command);
    command.env("FZPM_CONFIRM", "1");
    let mut child = command.spawn().expect("spawn script");
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(b"y\n")
        .unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("wait for script");
    let text = format!("{}{}", stdout(&output), stderr(&output));
    assert!(
        text.contains("Installation complete"),
        "pty output:\n{text}"
    );
    assert!(
        env.log_contents()
            .contains("pacman -S --needed --noconfirm -- neovim"),
        "log:\n{}",
        env.log_contents()
    );
}

#[test]
fn backend_output_is_shown_and_captured_for_json() {
    let env = TestEnv::new();
    env.script(
        "pacman",
        "#!/bin/sh\necho \"fake-pacman-output $*\"\necho \"fake-pacman-error\" >&2\nexit 0\n",
    );
    env.add_sync("extra", "foo", "1.0-1", "A package");
    refresh(&env, "available");
    env.clear_log();

    let human = env.run(&["--yes", "install", "foo"]);
    assert_success(&human);
    assert!(
        stdout(&human).contains("fake-pacman-output -S --needed --noconfirm -- foo"),
        "stdout:\n{}",
        stdout(&human)
    );
    assert!(stderr(&human).contains("fake-pacman-error"));

    let machine = env.run(&["--yes", "--json", "install", "foo"]);
    assert_success(&machine);
    let json = json_array(&machine);
    assert_eq!(json["success"], true);
    let command = &json["commands"][0];
    assert!(
        command["stdout"]
            .as_str()
            .unwrap_or_default()
            .contains("fake-pacman-output"),
        "json: {json}"
    );
    assert!(
        command["stderr"]
            .as_str()
            .unwrap_or_default()
            .contains("fake-pacman-error"),
        "json: {json}"
    );
}

#[test]
fn flatpak_backend_lists_scopes_and_plans_actions() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak",
        r#"#!/bin/sh
echo "flatpak $*" >> "$FZPM_TEST_LOG"
case "$1" in
  remotes) printf 'flathub\tsystem\nflathub\tuser\nvendor\tsystem\n' ;;
  remote-ls)
    case " $* " in
      *" --updates "*) printf 'org.example.App\tExample\t1.1\tflathub\tstable\tx86_64\n' ;;
      *) printf 'org.example.App\tExample\t1.0\tvendor\tstable\tx86_64\norg.example.App\tExample\t1.0\tflathub\tstable\tx86_64\n' ;;
    esac
    ;;
  list) printf 'org.example.App\tExample\t1.0\tflathub\tsystem\tstable\tx86_64\n' ;;
  search) printf 'org.example.App\tExample\t1.0\tstable\tflathub\n' ;;
esac
exit 0
"#,
    );
    let apt_get = env.script("apt-get", "#!/bin/sh\nexit 0\n");
    let flatpak_envs = |extra: &[(&str, &str)]| -> Vec<(String, String)> {
        let mut envs = vec![
            ("FZPM_BACKENDS".to_string(), "flatpak".to_string()),
            (
                "FZPM_FLATPAK_CMD".to_string(),
                flatpak.to_string_lossy().to_string(),
            ),
        ];
        for (k, v) in extra {
            envs.push((k.to_string(), v.to_string()));
        }
        envs
    };
    let run = |args: &[&str], extra: &[(&str, &str)]| {
        let envs = flatpak_envs(extra);
        let pairs: Vec<(&str, &str)> = envs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        env.run_with_env(args, &pairs)
    };
    let _ = apt_get;

    let refreshed = run(&["cache", "refresh", "--mode", "available", "--json"], &[]);
    assert_success(&refreshed);
    let list = run(&["--no-refresh", "list", "--available", "--json"], &[]);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(
        json.as_array().unwrap().len(),
        1,
        "the app ID is the Flatpak package identity: {json}"
    );
    assert_eq!(json[0]["backend"], "flatpak");
    assert_eq!(json[0]["repo"], "");
    assert_eq!(json[0]["scope"], "");
    assert_eq!(json[0]["version"], "1.0");
    assert_eq!(json[0]["key"], "flatpak:::org.example.App");

    let preview = run(&["__preview", "flatpak:::org.example.App"], &[]);
    assert_success(&preview);
    let text = stdout(&preview);
    assert!(text.contains("org.example.App"), "{text}");
    assert!(text.contains("1.0"), "{text}");

    env.clear_log();
    let install = run(&["--yes", "install", "flatpak:org.example.App"], &[]);
    assert_success(&install);
    let log = env.log_contents();
    assert!(
        log.contains("flatpak install -y --noninteractive org.example.App")
            && !log.contains("--system"),
        "available rows must let Flatpak choose the installation:\n{log}"
    );

    let installed = run(&["cache", "refresh", "--mode", "installed", "--json"], &[]);
    assert_success(&installed);

    let sudo_dry = run(
        &["--yes", "--dry-run", "remove", "flatpak:org.example.App"],
        &[("FZPM_NO_SUDO", "")],
    );
    assert_success(&sudo_dry);
    let sudo_text = stdout(&sudo_dry);
    let uninstall_line = sudo_text
        .lines()
        .find(|line| {
            line.contains(
                "flatpak uninstall -y --noninteractive --system org.example.App/x86_64/stable",
            )
        })
        .unwrap_or_default();
    let cleanup_line = sudo_text
        .lines()
        .find(|line| line.contains("flatpak uninstall -y --noninteractive --system --unused"))
        .unwrap_or_default();
    assert!(
        uninstall_line.starts_with("$ sudo -- ") && cleanup_line.starts_with("$ sudo -- "),
        "system application and runtime cleanup both need root:\n{sudo_text}"
    );

    env.clear_log();
    let remove = run(&["--yes", "remove", "flatpak:org.example.App"], &[]);
    assert_success(&remove);
    let log = env.log_contents();
    assert!(
        log.contains("flatpak uninstall -y --noninteractive --system org.example.App"),
        "log:\n{log}"
    );
    assert!(
        log.contains("flatpak uninstall -y --noninteractive --system --unused"),
        "remove must clean up unused runtimes by default:\n{log}"
    );

    let updates = run(&["cache", "refresh", "--mode", "updates", "--json"], &[]);
    assert_success(&updates);
    let list = run(&["--no-refresh", "list", "--updates", "--json"], &[]);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json.as_array().unwrap().len(), 1, "{json}");
    assert_eq!(json[0]["status"], "update:1.0");

    env.clear_log();
    let update = run(&["--yes", "update", "flatpak:org.example.App"], &[]);
    assert_success(&update);
    assert!(
        env.log_contents()
            .contains("flatpak update -y --noninteractive --system org.example.App"),
        "log:\n{}",
        env.log_contents()
    );
}

#[test]
fn apt_backend_reads_lists_and_status_and_plans_actions() {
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
  *--upgradable*) echo "foo/trixie 2.0 amd64 [upgradable from: 1.0]" ;;
  show*) printf 'Package: foo\nVersion: 2.0\nDescription: A test package\nHomepage: https://example.com/foo\nArchitecture: amd64\nMaintainer: Test <test@example.com>\n' ;;
  *) echo "Listing..."; echo "foo/trixie 2.0 amd64"; echo "bar/trixie 1.0 amd64" ;;
esac
exit 0
"#,
    );
    let lists = env.dir.path().join("apt-lists");
    fs::create_dir_all(&lists).unwrap();
    fs::write(
        lists.join("deb_debian_dists_trixie_main_binary-amd64_Packages"),
        "Package: foo\nVersion: 2.0\nDescription: A test package\nHomepage: https://example.com/foo\nInstalled-Size: 100\nSize: 2048\nDepends: libc6, libfoo\nArchitecture: amd64\nMaintainer: Test <test@example.com>\n\nPackage: foo\nVersion: 1.5\nDescription: Older foo\nArchitecture: amd64\n\nPackage: bar\nVersion: 1.0\nDescription: Another package\nArchitecture: amd64\n\n",
    )
    .unwrap();
    let status = env.dir.path().join("dpkg-status");
    fs::write(
        &status,
        "Package: bar\nStatus: install ok installed\nVersion: 1.0\nDescription: Another package\nArchitecture: amd64\n\n",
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

    // The ALL card must show apt's full sudo/env wrapper, not just the command.
    let mut sudo_envs = extra.to_vec();
    sudo_envs.push(("FZPM_NO_SUDO", ""));
    let card = env.run_with_env(&["__preview", "__all__"], &sudo_envs);
    assert_success(&card);
    let card_text = stdout(&card);
    assert!(
        card_text.contains("sudo '--preserve-env=DEBIAN_FRONTEND,APT_LISTCHANGES_FRONTEND' --"),
        "the ALL card must show apt's sudo/env wrapper:\n{card_text}"
    );
    assert!(
        card_text.contains("apt-get update") && card_text.contains("apt-get upgrade -y"),
        "the ALL card must show the full apt plan:\n{card_text}"
    );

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
    assert_eq!(foo["repo"], "trixie");
    assert_eq!(foo["version"], "2.0");

    let preview = env.run_with_env(&["__preview", "apt:trixie::foo"], &extra);
    assert_success(&preview);
    let text = stdout(&preview);
    assert!(text.contains("Package: foo"), "{text}");
    assert!(text.contains("Version: 2.0"), "{text}");
    assert!(text.contains("A test package"), "{text}");

    env.clear_log();
    let install = env.run_with_env(&["--yes", "install", "foo"], &extra);
    assert_success(&install);
    let log = env.log_contents();
    assert!(
        log.contains("apt-get update") && log.contains("apt-get install -y -- foo"),
        "apt must refresh its indexes before installing:\n{log}"
    );
    assert!(
        log.find("apt-get update") < log.find("apt-get install -y -- foo"),
        "the apt-get update plan must run first:\n{log}"
    );

    // `rpm:amd64` is an apt architecture-qualified package name, not a pin to
    // the dnf backend (which is not available in this environment).
    env.clear_log();
    let arch_qualified = env.run_with_env(&["--yes", "install", "rpm:amd64"], &extra);
    assert_success(&arch_qualified);
    assert!(
        env.log_contents()
            .contains("apt-get install -y -- rpm:amd64"),
        "an apt arch qualifier was rejected or sent to the wrong backend:\n{}",
        env.log_contents()
    );

    env.clear_log();
    let updates = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &extra);
    assert_success(&updates);
    let list = env.run_with_env(&["--no-refresh", "list", "--updates", "--json"], &extra);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json.as_array().unwrap().len(), 1, "{json}");
    assert_eq!(json[0]["name"], "foo");
    assert_eq!(json[0]["status"], "update:1.0");

    env.clear_log();
    let update = env.run_with_env(&["--yes", "update", "foo"], &extra);
    assert_success(&update);
    assert!(
        env.log_contents()
            .contains("apt-get install -y --only-upgrade -- foo"),
        "log:\n{}",
        env.log_contents()
    );

    // An arch-qualified name that is only present as a base cache row is
    // passed through to the manager. Its plan must name the requested variant,
    // not reuse the base row's identity.
    let installed = env.run_with_env(
        &["cache", "refresh", "--mode", "installed", "--json"],
        &extra,
    );
    assert_success(&installed);
    env.clear_log();
    let qualified = env.run_with_env(&["--yes", "update", "foo:amd64"], &extra);
    assert_success(&qualified);
    assert!(
        env.log_contents()
            .contains("apt-get install -y --only-upgrade -- foo:amd64"),
        "an arch-qualified update must keep the requested name:\n{}",
        env.log_contents()
    );

    // A current update cache must not turn an unknown qualified name into a
    // silent success just because no exact row matched.
    let missing = env.run_with_env(&["--yes", "update", "missing:amd64"], &extra);
    assert_eq!(
        missing.status.code(),
        Some(2),
        "stderr: {}",
        stderr(&missing)
    );
    assert!(
        stderr(&missing).contains("not installed"),
        "stderr: {}",
        stderr(&missing)
    );
}

#[test]
fn explicit_refresh_prompts_and_refreshes_apt_with_sudo() {
    let env = TestEnv::new();
    env.pacman_script();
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
    let apt_get = env.script(
        "apt-get",
        "#!/bin/sh\necho \"apt-get $*\" >> \"$FZPM_TEST_LOG\"\nexit 0\n",
    );
    let apt = env.script(
        "apt",
        r#"#!/bin/sh
echo "apt $*" >> "$FZPM_TEST_LOG"
case "$*" in
  *--upgradable*) echo "foo/trixie 2.0 amd64 [upgradable from: 1.0]" ;;
esac
exit 0
"#,
    );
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
        ("FZPM_NO_SUDO", ""),
    ];

    let refreshed = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &extra);
    assert_success(&refreshed);
    let summary = json_array(&refreshed);
    assert_eq!(summary["total"], 1, "{summary}");

    let log = env.log_contents();
    assert!(log.contains("sudo -n true"), "log:\n{log}");
    assert!(
        log.contains("sudo --") && log.contains("apt-get update"),
        "apt metadata must be refreshed with sudo:\n{log}"
    );

    let info = env.run_with_env(&["cache", "info", "--json"], &extra);
    assert_success(&info);
    let info = json_array(&info);
    let updates = info
        .as_array()
        .unwrap()
        .iter()
        .find(|mode| mode["mode"] == "updates")
        .unwrap();
    let apt = updates["backends"]
        .as_array()
        .unwrap()
        .iter()
        .find(|backend| backend["backend"] == "apt")
        .unwrap();
    assert!(
        apt["note"]
            .as_str()
            .unwrap_or_default()
            .contains("fresh via apt-get update (sudo)"),
        "{apt}"
    );
}

#[test]
fn fzf_filter_matches_only_the_package_name_and_ranks_exact_first() {
    if !has_program("fzf") {
        eprintln!("skipping: fzf is not available");
        return;
    }
    let run_filter = |query: &str, input: &str| {
        let mut child = Command::new("fzf")
            .args([
                "--filter",
                query,
                "--delimiter=\t",
                "--with-nth=1",
                "--nth=1",
                "--tiebreak=begin,index",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn fzf");
        child
            .stdin
            .as_mut()
            .expect("fzf stdin")
            .write_all(input.as_bytes())
            .unwrap();
        drop(child.stdin.take());
        child.wait_with_output().expect("fzf output")
    };

    let input = "neovim\tpacman:extra::neovim\nbob\taur:aur::bob\n";
    let name_match = run_filter("neovim", input);
    assert!(stdout(&name_match).contains("pacman:extra::neovim"));
    assert!(!stdout(&name_match).contains("aur:aur::bob"));

    let description_match = run_filter("manager", input);
    assert_eq!(
        description_match.status.code(),
        Some(1),
        "descriptions must not match: {}",
        stdout(&description_match)
    );

    let repo_match = run_filter("extra", input);
    assert_eq!(
        repo_match.status.code(),
        Some(1),
        "repositories must not match: {}",
        stdout(&repo_match)
    );

    // Regression: with `--tiebreak=length` the whole line length (including a
    // long description) outranked an exact name match. The exact name must be
    // first even though its description is much longer.
    let ranking_input = "discord\tpacman:extra::discord\ndiscord-account-manager-git\taur:aur::discord-account-manager-git\n";
    let ranked = run_filter("discord", ranking_input);
    let first = stdout(&ranked);
    let first_line = first.lines().next().unwrap_or_default();
    assert!(
        first_line.starts_with("discord\t"),
        "exact name must rank first, got: {first}"
    );
    // Duplicate names from different sources must both remain present even
    // though the visible text is identical.
    let dupes = "neovim\tone\nneovim\ttwo\n";
    let dup_result = run_filter("", dupes);
    assert_eq!(
        dup_result.status.code(),
        Some(0),
        "duplicate names should be kept: {}",
        stdout(&dup_result)
    );
    assert_eq!(stdout(&dup_result).lines().count(), 2);
}

#[test]
fn dnf_backend_uses_native_candidates_and_check_update() {
    let env = TestEnv::new();
    let dnf = env.script(
        "dnf",
        r#"#!/bin/sh
echo "dnf $*" >> "$FZPM_TEST_LOG"
case "$*" in
  *"repoquery --installed"*) printf 'foo\t1.0\n' ;;
  *"check-update"*) printf 'foo.x86_64\t2.0\trepo-a\n'; exit 100 ;;
  *"repoquery --available"*) printf 'foo\t2.0\tSummary\trepo-a\t100\t200\thttps://example.com/foo\tMIT\tx86_64\nbar\t1.0\tBar\trepo-a\t10\t20\thttps://example.com/bar\tMIT\tx86_64\n' ;;
esac
exit 0
"#,
    );
    let envs = [
        ("FZPM_BACKENDS", "dnf"),
        ("FZPM_DNF_CMD", dnf.to_str().unwrap()),
    ];

    let refreshed = env.run_with_env(
        &["cache", "refresh", "--mode", "available", "--json"],
        &envs,
    );
    assert_success(&refreshed);
    let list = env.run_with_env(&["--no-refresh", "list", "--available", "--json"], &envs);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json.as_array().unwrap().len(), 2, "{json}");
    let foo = json
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "foo")
        .unwrap();
    assert_eq!(foo["version"], "2.0");
    assert_eq!(foo["repo"], "repo-a");

    env.clear_log();
    let install = env.run_with_env(&["--yes", "install", "foo"], &envs);
    assert_success(&install);
    assert!(
        env.log_contents()
            .contains("dnf -y --refresh install -- foo"),
        "log:\n{}",
        env.log_contents()
    );

    let updates = env.run_with_env(&["cache", "refresh", "--mode", "updates", "--json"], &envs);
    assert_success(&updates);
    let list = env.run_with_env(&["--no-refresh", "list", "--updates", "--json"], &envs);
    assert_success(&list);
    let json = json_array(&list);
    assert_eq!(json.as_array().unwrap().len(), 1, "{json}");
    assert_eq!(json[0]["name"], "foo");
    assert_eq!(json[0]["version"], "2.0");
    assert_eq!(json[0]["status"], "update:1.0");

    env.clear_log();
    let update = env.run_with_env(&["--yes", "update", "foo"], &envs);
    assert_success(&update);
    assert!(
        env.log_contents()
            .contains("dnf -y --refresh upgrade -- foo"),
        "log:\n{}",
        env.log_contents()
    );
}

/// A fake program that records the argv it receives and then creates a marker
/// with a shell builtin. The marker is only created after the log is closed,
/// so the detached process can never be observed mid-write and the script
/// still works when the test gives it a restricted `PATH`.
fn recorder_script(log: &Path) -> String {
    format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{log}'\n: > '{log}.done'\n",
        log = log.display()
    )
}

fn named_terminal_recorder(dir: &Path, name: &str, log: &Path) -> std::path::PathBuf {
    let recorder = dir.join(name);
    write_script(&recorder, &recorder_script(log));
    recorder
}

fn terminal_recorder(dir: &Path, log: &Path) -> std::path::PathBuf {
    named_terminal_recorder(dir, "kitty", log)
}

fn wait_for_recorder(path: &Path) -> String {
    let mut done = path.as_os_str().to_owned();
    done.push(".done");
    let done = Path::new(&done);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if done.exists() {
            return fs::read_to_string(path).unwrap_or_default();
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the terminal recorder at {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Run fzpm with the caller's `$TERMINAL`/`$FZPM_TERMINAL` removed so the
/// test's explicit environment is the only thing it sees.
fn run_launcher(env: &TestEnv, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut command = env.command();
    command
        .args(args)
        .env_remove("TERMINAL")
        .env_remove("FZPM_TERMINAL")
        .env_remove("FZPM_TERMINAL_CHILD");
    for (key, value) in envs {
        command.env(key, value);
    }
    command.stdin(Stdio::null()).output().expect("run fzpm")
}

fn run_terminal_launcher(env: &TestEnv, envs: &[(&str, &str)]) -> Output {
    run_launcher(env, &["--terminal", "install"], envs)
}

#[test]
fn terminal_launcher_uses_env_override() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args");
    let recorder = terminal_recorder(dir.path(), &log);

    let output = run_terminal_launcher(&env, &[("FZPM_TERMINAL", recorder.to_str().unwrap())]);
    assert_success(&output);

    let recorded = wait_for_recorder(&log);
    assert!(recorded.contains("--hold"), "{recorded}");
    assert!(recorded.contains("--terminal"), "{recorded}");
    assert!(recorded.contains("install"), "{recorded}");
}

#[test]
fn terminal_launcher_uses_cached_terminal() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args");
    let recorder = terminal_recorder(dir.path(), &log);
    let entry = serde_json::json!({"v": 1, "argv": [recorder.to_string_lossy()]});
    fs::write(
        env.cache.join("terminal"),
        serde_json::to_vec(&entry).unwrap(),
    )
    .unwrap();

    // Keep detection from finding a real terminal: the cache must be enough.
    let output = run_terminal_launcher(&env, &[("PATH", env.bin.to_str().unwrap())]);
    assert_success(&output);

    let recorded = wait_for_recorder(&log);
    assert!(recorded.contains("--hold"), "{recorded}");
}

#[test]
fn terminal_launcher_falls_back_when_cached_program_is_missing() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args");
    terminal_recorder(dir.path(), &log);
    let entry = serde_json::json!({"v": 1, "argv": ["/definitely/not/a/terminal"]});
    fs::write(
        env.cache.join("terminal"),
        serde_json::to_vec(&entry).unwrap(),
    )
    .unwrap();

    let output = run_terminal_launcher(&env, &[("PATH", dir.path().to_str().unwrap())]);
    assert_success(&output);

    let recorded = wait_for_recorder(&log);
    assert!(recorded.contains("--hold"), "{recorded}");
    let updated = fs::read_to_string(env.cache.join("terminal")).unwrap();
    assert!(updated.contains("kitty"), "{updated}");
}

#[test]
fn terminal_launcher_skips_non_executable_terminals() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args");
    // `ghostty` comes before `kitty` in the builtin fallback, but a plain file
    // with that name must be skipped instead of failing the launch.
    fs::write(dir.path().join("ghostty"), "#!/bin/sh\n").unwrap();
    terminal_recorder(dir.path(), &log);

    let output = run_terminal_launcher(&env, &[("PATH", dir.path().to_str().unwrap())]);
    assert_success(&output);

    let recorded = wait_for_recorder(&log);
    assert!(recorded.contains("--hold"), "{recorded}");
    let updated = fs::read_to_string(env.cache.join("terminal")).unwrap();
    assert!(updated.contains("kitty"), "{updated}");
}

#[test]
fn terminal_launcher_requires_the_terminal_flag() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args");
    terminal_recorder(dir.path(), &log);
    let path = format!(
        "{}:{}:{}",
        dir.path().display(),
        env.bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let output = env.run_with_env(&["cache", "path"], &[("PATH", &path)]);
    assert_success(&output);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!log.exists(), "the launcher ran without --terminal");
}

#[test]
fn terminal_launcher_prefers_env_over_cache() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let cached_log = dir.path().join("cached.args");
    let env_log = dir.path().join("env.args");
    let cached = dir.path().join("kitty");
    let from_env = dir.path().join("alacritty");
    write_script(&cached, &recorder_script(&cached_log));
    write_script(&from_env, &recorder_script(&env_log));
    let entry = serde_json::json!({"v": 1, "argv": [cached.to_string_lossy()]});
    fs::write(
        env.cache.join("terminal"),
        serde_json::to_vec(&entry).unwrap(),
    )
    .unwrap();

    let output = run_terminal_launcher(&env, &[("FZPM_TERMINAL", from_env.to_str().unwrap())]);
    assert_success(&output);

    let recorded = wait_for_recorder(&env_log);
    assert!(recorded.contains("--hold"), "{recorded}");
    assert!(
        !cached_log.exists(),
        "FZPM_TERMINAL must bypass the terminal cache"
    );
}

#[test]
fn terminal_launcher_notifies_when_the_terminal_changes() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let kitty_log = dir.path().join("kitty.args");
    let notify_log = dir.path().join("notify.args");
    let kitty = dir.path().join("kitty");
    write_script(&kitty, &recorder_script(&kitty_log));
    // `ghostty` comes before `kitty` in the builtin fallback.
    write_script(&dir.path().join("ghostty"), "#!/bin/sh\nexit 0\n");
    write_script(
        &dir.path().join("notify-send"),
        &recorder_script(&notify_log),
    );
    let entry = serde_json::json!({"v": 1, "argv": [kitty.to_string_lossy()]});
    fs::write(
        env.cache.join("terminal"),
        serde_json::to_vec(&entry).unwrap(),
    )
    .unwrap();

    let output = run_terminal_launcher(&env, &[("PATH", dir.path().to_str().unwrap())]);
    assert_success(&output);

    wait_for_recorder(&kitty_log);
    let updated = fs::read_to_string(env.cache.join("terminal")).unwrap();
    assert!(updated.contains("ghostty"), "{updated}");
    let notified = fs::read_to_string(&notify_log).unwrap_or_default();
    assert!(
        notified.contains("terminal change detected"),
        "notify-send args:\n{notified}"
    );
}

#[test]
fn terminal_launcher_skips_xdg_terminal_exec_without_print_cmd() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let xte_marker = dir.path().join("xte.args");
    let kitty_log = dir.path().join("kitty.args");
    write_script(
        &dir.path().join("xdg-terminal-exec"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 0\n",
            xte_marker.display()
        ),
    );
    write_script(&dir.path().join("kitty"), &recorder_script(&kitty_log));

    let output = run_terminal_launcher(&env, &[("PATH", dir.path().to_str().unwrap())]);
    assert_success(&output);

    let recorded = wait_for_recorder(&kitty_log);
    assert!(recorded.contains("--hold"), "{recorded}");
    assert!(
        !xte_marker.exists(),
        "xdg-terminal-exec without --print-cmd must not run"
    );
}

#[test]
fn terminal_launcher_uses_xdg_terminal_exec_print_cmd() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args");
    let recorder = terminal_recorder(dir.path(), &log);
    // Emulate a real `xdg-terminal-exec --print-cmd`: the terminal invocation
    // is followed by the command it was asked to run.
    write_script(
        &dir.path().join("xdg-terminal-exec"),
        &format!(
            "#!/bin/sh\n# --print-cmd\nshift\nprintf '%s\\n' '{}'\nprintf '%s\\n' \"$@\"\n",
            recorder.display()
        ),
    );

    let output = run_terminal_launcher(&env, &[("PATH", dir.path().to_str().unwrap())]);
    assert_success(&output);

    let recorded = wait_for_recorder(&log);
    assert!(recorded.contains("--hold"), "{recorded}");
}

#[test]
fn terminal_launcher_keeps_the_xdg_terminal_exec_argument() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args");
    let recorder = named_terminal_recorder(dir.path(), "alacritty", &log);
    // Emulate a real `xdg-terminal-exec --print-cmd`: it emits the terminal's
    // exec argument only when it is also given the command to run, followed
    // by that command.
    write_script(
        &dir.path().join("xdg-terminal-exec"),
        &format!(
            "#!/bin/sh\n# --print-cmd\nshift\n\
             if [ \"$#\" -gt 0 ]; then\n\
             printf '%s\\n' '{recorder}' '-e'\n\
             printf '%s\\n' \"$@\"\n\
             else\n\
             printf '%s\\n' '{recorder}'\n\
             fi\n",
            recorder = recorder.display()
        ),
    );

    let output = run_terminal_launcher(&env, &[("PATH", dir.path().to_str().unwrap())]);
    assert_success(&output);

    let recorded = wait_for_recorder(&log);
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(lines.first().copied(), Some("-e"), "{recorded}");
    assert!(
        lines.get(1).is_some_and(|line| line.ends_with("/fzpm")),
        "expected the fzpm binary after -e: {recorded}"
    );
    assert_eq!(
        &lines[2..],
        &["--hold", "--terminal", "install"][..],
        "{recorded}"
    );
}

#[test]
fn terminal_launcher_uses_terminal_env_and_appends_the_exec_argument() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args");
    let recorder = named_terminal_recorder(dir.path(), "alacritty", &log);

    let output = run_terminal_launcher(&env, &[("TERMINAL", recorder.to_str().unwrap())]);
    assert_success(&output);

    let recorded = wait_for_recorder(&log);
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(lines.first().copied(), Some("-e"), "{recorded}");
    assert!(
        lines.get(1).is_some_and(|line| line.ends_with("/fzpm")),
        "expected the fzpm binary after -e: {recorded}"
    );
    assert_eq!(
        &lines[2..],
        &["--hold", "--terminal", "install"][..],
        "{recorded}"
    );
}

#[test]
fn terminal_launcher_appends_the_exec_argument_for_every_builtin_terminal() {
    let cases: &[(&str, &[&str])] = &[
        ("ghostty", &["-e"]),
        ("kitty", &[]),
        ("alacritty", &["-e"]),
        ("foot", &[]),
        ("wezterm", &["start", "--"]),
        ("konsole", &["-e"]),
        ("gnome-terminal", &["--"]),
        ("xfce4-terminal", &["--execute"]),
        ("terminator", &["-x"]),
        ("mate-terminal", &["--"]),
        ("urxvt", &["-e"]),
        ("xterm", &["-e"]),
        ("st", &["-e"]),
    ];

    for &(name, suffix) in cases {
        let env = TestEnv::new();
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("args");
        named_terminal_recorder(dir.path(), name, &log);

        let output = run_terminal_launcher(&env, &[("PATH", dir.path().to_str().unwrap())]);
        assert_success(&output);

        let recorded = wait_for_recorder(&log);
        let lines: Vec<&str> = recorded.lines().collect();
        assert_eq!(&lines[..suffix.len()], suffix, "{name}: {recorded}");
        assert!(
            lines
                .get(suffix.len())
                .is_some_and(|line| line.ends_with("/fzpm")),
            "{name}: expected the fzpm binary after {suffix:?}: {recorded}"
        );
        assert_eq!(
            &lines[suffix.len() + 1..],
            &["--hold", "--terminal", "install"][..],
            "{name}: {recorded}"
        );
    }
}

#[test]
fn terminal_launcher_appends_the_exec_argument_for_fzpm_terminal() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args");
    let recorder = named_terminal_recorder(dir.path(), "alacritty", &log);

    let output = run_terminal_launcher(&env, &[("FZPM_TERMINAL", recorder.to_str().unwrap())]);
    assert_success(&output);

    let recorded = wait_for_recorder(&log);
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(lines.first().copied(), Some("-e"), "{recorded}");
    assert!(
        lines.get(1).is_some_and(|line| line.ends_with("/fzpm")),
        "expected the fzpm binary after -e: {recorded}"
    );
    assert_eq!(
        &lines[2..],
        &["--hold", "--terminal", "install"][..],
        "{recorded}"
    );
}

#[test]
fn terminal_launcher_does_not_launch_for_help_or_version() {
    for args in [["--terminal", "--help"], ["--terminal", "--version"]] {
        let env = TestEnv::new();
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("args");
        terminal_recorder(dir.path(), &log);

        let output = run_launcher(&env, &args, &[("PATH", dir.path().to_str().unwrap())]);
        assert_success(&output);
        std::thread::sleep(Duration::from_millis(100));
        assert!(!log.exists(), "the launcher ran for {args:?}");
    }
}

#[test]
fn terminal_launcher_ignores_terminal_after_the_separator() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args");
    terminal_recorder(dir.path(), &log);

    let output = run_launcher(
        &env,
        &["cache", "path", "--", "--terminal"],
        &[("PATH", dir.path().to_str().unwrap())],
    );
    // `cache path` takes no positional argument, so clap rejects the extra one.
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        !log.exists(),
        "a --terminal after the separator must not start the launcher"
    );
}

#[test]
fn terminal_launcher_prefers_fzpm_terminal_over_terminal() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let terminal_log = dir.path().join("terminal.args");
    let fzpm_log = dir.path().join("fzpm.args");
    let from_terminal = named_terminal_recorder(dir.path(), "kitty", &terminal_log);
    let from_fzpm = named_terminal_recorder(dir.path(), "alacritty", &fzpm_log);

    let output = run_terminal_launcher(
        &env,
        &[
            ("TERMINAL", from_terminal.to_str().unwrap()),
            ("FZPM_TERMINAL", from_fzpm.to_str().unwrap()),
        ],
    );
    assert_success(&output);

    let recorded = wait_for_recorder(&fzpm_log);
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(lines.first().copied(), Some("-e"), "{recorded}");
    assert_eq!(
        &lines[2..],
        &["--hold", "--terminal", "install"][..],
        "{recorded}"
    );
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        !terminal_log.exists(),
        "FZPM_TERMINAL must take precedence over $TERMINAL"
    );
}

#[test]
fn terminal_launcher_does_not_duplicate_hold() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args");
    terminal_recorder(dir.path(), &log);

    let output = run_launcher(
        &env,
        &["--hold", "--terminal", "install"],
        &[("PATH", dir.path().to_str().unwrap())],
    );
    assert_success(&output);

    let recorded = wait_for_recorder(&log);
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(
        lines.iter().filter(|line| **line == "--hold").count(),
        1,
        "{recorded}"
    );
    assert_eq!(
        &lines[1..],
        &["--hold", "--terminal", "install"][..],
        "{recorded}"
    );
}

#[test]
fn terminal_launcher_adds_hold_when_only_a_package_is_named_hold() {
    let env = TestEnv::new();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args");
    terminal_recorder(dir.path(), &log);

    let output = run_launcher(
        &env,
        &["--terminal", "install", "--", "--hold"],
        &[("PATH", dir.path().to_str().unwrap())],
    );
    assert_success(&output);

    let recorded = wait_for_recorder(&log);
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(
        &lines[1..],
        &["--hold", "--terminal", "install", "--", "--hold"][..],
        "{recorded}"
    );
}
