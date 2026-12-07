// SPDX-License-Identifier: GPL-2.0-only

//! Broad end-to-end coverage for every command, backend and error path.
//!
//! The tests in `cli.rs` exercise the primary flows. This file fills in the
//! less common branches: usage errors, JSON errors, human output, cache
//! management, passthrough resolution, picker cancellation/failure, preview
//! fallbacks and the backend-specific edge cases.

#[path = "../common/mod.rs"]
mod common;

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use common::*;


mod backends;
mod cache;
mod cli;
mod picker;
mod preview;
mod signals;

fn refresh(env: &TestEnv, mode: &str) -> String {
    let output = env.run(&["cache", "refresh", "--mode", mode, "--json"]);
    assert_success(&output);
    stdout(&output)
}

fn pty_child(env: &TestEnv, args: &str, extra_env: &[(&str, &str)]) -> std::process::Child {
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
    for (key, value) in extra_env {
        command.env(key, value);
    }
    command.spawn().expect("spawn script")
}

fn pty_run(env: &TestEnv, args: &str, input: &str) -> std::process::Output {
    // These helpers exercise the opt-in confirmation prompt.
    let mut child = pty_child(env, args, &[("FZPM_CONFIRM", "1")]);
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
    let mut child = pty_child(env, args, &[]);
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
