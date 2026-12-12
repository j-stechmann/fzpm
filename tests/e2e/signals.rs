// SPDX-License-Identifier: GPL-2.0-only

use super::*;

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
