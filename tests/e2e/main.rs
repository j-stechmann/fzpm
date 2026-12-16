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
use std::io::{Read, Write};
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

const HOLD_PROMPT: &[u8] = b"Press any key to close.";

/// Run a `--hold` command in a pty. `before_prompt` is typed while fzpm is
/// still starting; `key` is typed once the hold prompt is visible. The stale
/// key must be discarded, and `key` must close the window.
fn pty_hold(env: &TestEnv, args: &str, before_prompt: Option<&str>, key: &str) -> String {
    let mut child = pty_child(env, args, &[]);
    let mut stdin = child.stdin.take().expect("stdin");
    if let Some(stale) = before_prompt {
        stdin.write_all(stale.as_bytes()).unwrap();
    }

    let mut stdout = child.stdout.take().expect("stdout");
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let sink = seen.clone();
    let reader = std::thread::spawn(move || {
        let mut chunk = [0u8; 256];
        while let Ok(n) = stdout.read(&mut chunk) {
            if n == 0 {
                break;
            }
            sink.lock().unwrap().extend_from_slice(&chunk[..n]);
        }
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if child.try_wait().expect("try_wait").is_some() {
            let text = String::from_utf8_lossy(&seen.lock().unwrap()).to_string();
            panic!("fzpm exited without waiting at the hold prompt: {text}");
        }
        let prompted = seen
            .lock()
            .unwrap()
            .windows(HOLD_PROMPT.len())
            .any(|window| window == HOLD_PROMPT);
        if prompted {
            break;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            panic!("fzpm did not print the hold prompt");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // A build that consumes the stale key closes as soon as it reaches the
    // prompt. Wait before sending the real key so that bug cannot hide behind
    // the test's next write.
    std::thread::sleep(std::time::Duration::from_millis(150));
    if child.try_wait().expect("try_wait").is_some() {
        let text = String::from_utf8_lossy(&seen.lock().unwrap()).to_string();
        panic!("fzpm closed before a key was pressed at the hold prompt: {text}");
    }

    if let Err(err) = stdin.write_all(key.as_bytes()) {
        let text = String::from_utf8_lossy(&seen.lock().unwrap()).to_string();
        panic!("could not write the key to fzpm --hold: {err}: {text}");
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if child.try_wait().expect("try_wait").is_some() {
            break;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            panic!("fzpm --hold did not exit after a key pressed at the prompt");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    drop(stdin);
    reader.join().expect("join output reader");
    let status = child.wait().expect("wait for script");
    let text = String::from_utf8_lossy(&seen.lock().unwrap()).to_string();
    assert!(status.success(), "fzpm --hold failed: {text}");
    text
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
