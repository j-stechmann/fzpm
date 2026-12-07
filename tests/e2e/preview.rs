// SPDX-License-Identifier: GPL-2.0-only

use super::*;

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
