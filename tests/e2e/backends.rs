// SPDX-License-Identifier: GPL-2.0-only

use super::*;

#[test]
fn preview_all_unknown_aur_missing_and_errors() {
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
        stdout(&all).contains("Commands to run:"),
        "{}",
        stdout(&all)
    );
    assert!(
        stdout(&all).contains("pacman -Syu --noconfirm"),
        "{}",
        stdout(&all)
    );
    assert!(
        !stdout(&all).contains("Covers each enabled")
            && !stdout(&all).contains("administrator credentials")
            && !stdout(&all).contains("refreshes in the background"),
        "the ALL card must not explain backend or runtime details:\n{}",
        stdout(&all)
    );
    assert!(
        !stdout(&all).contains("flatpak"),
        "the ALL card must not advertise an undetected backend:\n{}",
        stdout(&all)
    );

    // The card and the action share `sudo::final_argv`, so a plan that needs
    // root must show the wrapper.
    let sudo_card = env.run_with_env(&["__preview", "__all__"], &[("FZPM_NO_SUDO", "")]);
    assert_success(&sudo_card);
    let sudo_text = stdout(&sudo_card);
    assert!(
        sudo_text.contains("sudo -- ") && sudo_text.contains("pacman -Syu --noconfirm"),
        "the ALL card must show the executed sudo wrapper:\n{sudo_text}"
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
    assert!(both_text.contains("paru"), "{both_text}");
    assert!(
        both_text.contains("-Syu --sudoloop --noconfirm"),
        "{both_text}"
    );
    assert!(
        !both_text.contains("pacman -Syu"),
        "an available AUR helper must replace the pacman sysupgrade:\n{both_text}"
    );
    assert!(!both_text.contains("AUR helper upgrades"), "{both_text}");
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
        stdout(&aur_only).contains("paru") && stdout(&aur_only).contains("Commands to run:"),
        "an AUR-only full upgrade must still show its planned command:\n{}",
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
        card_text.contains("Cached packages to update (1):")
            && card_text
                .lines()
                .any(|line| line.starts_with("  org.example.App  ") && line.contains("2.0")),
        "the ALL card must list the cached package update:\n{card_text}"
    );
    assert!(
        card_text.find("Commands to run:").unwrap()
            < card_text.find("Cached packages to update").unwrap(),
        "the ALL card must keep commands visible above a long package list:\n{card_text}"
    );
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
fn all_card_omits_cached_packages_when_no_upgrade_commands_are_planned() {
    let env = TestEnv::new();
    let flatpak = env.script(
        "flatpak-stale-installations",
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --columns=installation "*) printf 'system\n' ;;
      *" --json "*) exit 0 ;;
      *) printf 'org.example.App\tExample\t1.0\tflathub\tsystem\tstable\tx86_64\n' ;;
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

    let before = env.run_with_env(&["__preview", "__all__"], &envs);
    assert_success(&before);
    assert!(
        stdout(&before).contains("Cached packages to update (1):"),
        "the cached update row must be listed while the app is installed:\n{}",
        stdout(&before)
    );

    // The app was removed outside fzpm and the cache was not invalidated: no
    // installation remains for Flatpak to upgrade.
    env.script("flatpak-stale-installations", "#!/bin/sh\nexit 0\n");
    let card = env.run_with_env(&["__preview", "__all__"], &envs);
    assert_success(&card);
    let text = stdout(&card);
    assert!(
        text.contains("No upgrade commands are needed for the enabled backends.")
            && !text.contains("Cached packages to update")
            && !text.contains("cached update list")
            && !text.contains("org.example.App"),
        "the ALL card must not list packages or promise a refresh when no command will run:\n{text}"
    );

    // A stale cache must not add a warning that the full upgrade will refresh
    // metadata when there is still no command to run.
    fs::write(env.cache.join("v11/generation"), "stale-generation").unwrap();
    let stale_card = env.run_with_env(&["__preview", "__all__"], &envs);
    assert_success(&stale_card);
    let stale_text = stdout(&stale_card);
    assert!(
        stale_text.contains("No upgrade commands are needed for the enabled backends.")
            && !stale_text.contains("cached update list")
            && !stale_text.contains("Cached packages to update"),
        "the ALL card must not promise a refresh when no command will run:\n{stale_text}"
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
    // A user can point FZPM_FLATPAK_CMD at a wrapper such as flatpak-host.
    // The card must show the executable the action will actually use instead
    // of substituting a more familiar name.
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

    let confirm_envs = [envs[0], envs[1], ("FZPM_CONFIRM", "1")];
    let both_refs = env.run_with_env(
        &[
            "--no-refresh",
            "--dry-run",
            "remove",
            "flatpak:org.example.App/x86_64/stable",
            "flatpak:org.example.App/x86_64/beta",
        ],
        &confirm_envs,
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
        "the confirmation summary must distinguish installed refs:\n{text}"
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
    let confirm_envs = [envs[0], envs[1], ("FZPM_CONFIRM", "1")];
    let dry = env.run_with_env(
        &["--dry-run", "install", "flatpak:org.example.App"],
        &confirm_envs,
    );
    assert_success(&dry);
    let text = stdout(&dry);
    assert!(
        text.contains("The following 1 package will be installed:")
            && !text.contains("flathub,flathub-beta")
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

    let confirm_envs = [envs[0], envs[1], ("FZPM_CONFIRM", "1")];
    let install = env.run_with_env(
        &["--no-refresh", "--dry-run", "install", "org.example.App"],
        &confirm_envs,
    );
    assert_success(&install);
    let summary = stdout(&install);
    assert!(
        summary.contains("2.0") && !summary.contains(" 1.0 "),
        "the install summary must show the remote candidate:\n{summary}"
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
