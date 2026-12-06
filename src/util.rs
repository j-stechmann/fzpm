// SPDX-License-Identifier: GPL-2.0-only

use std::ffi::OsStr;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{AppError, Result};

pub fn parse_mode_name(value: &str) -> Option<crate::cache::Mode> {
    match value {
        "available" => Some(crate::cache::Mode::Available),
        "installed" => Some(crate::cache::Mode::Installed),
        "updates" => Some(crate::cache::Mode::Updates),
        _ => None,
    }
}

/// Render a count with the correct noun form, e.g. `1 package`, `2 packages`.
pub fn count_label(count: usize, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}

/// Write to stdout, ignoring a closed pipe (e.g. `fzpm list | head`).
pub fn safe_print(value: &str) {
    use std::io::Write;
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = lock.write_all(value.as_bytes());
}

pub fn safe_println(args: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = writeln!(lock, "{args}");
}

/// Map `f` over `items` on up to `available_parallelism()` threads.
///
/// Results keep the input order, so callers that merge sorted inputs stay
/// deterministic regardless of which worker finishes first. Small inputs and
/// single-CPU hosts fall back to a plain serial map.
pub fn parallel_map<T, R, F>(items: &[T], f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    let workers = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1)
        .min(items.len());
    if workers <= 1 {
        return items.iter().map(&f).collect();
    }
    let chunk = items.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .chunks(chunk)
            .map(|slice| scope.spawn(|| slice.iter().map(&f).collect::<Vec<R>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().expect("parallel_map worker panicked"))
            .collect()
    })
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Render an epoch timestamp as `YYYY-MM-DD HH:MM UTC`.
pub fn format_timestamp(secs: i64) -> String {
    if secs <= 0 {
        return "unknown".to_string();
    }
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02} UTC",
        year,
        month,
        day,
        rem / 3600,
        (rem % 3600) / 60
    )
}

/// Howard Hinnant's days-from-civil algorithm, inverted.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

/// Replace characters that would break the tab/newline separated cache format.
pub fn sanitize_field(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\t' | '\n' | '\r' | '\u{1f}' => out.push(' '),
            ch if ch.is_control() => out.push(' '),
            ch => out.push(ch),
        }
    }
    out.trim().to_string()
}

/// Collapse tabs, newlines and repeated whitespace so a multi-line manager
/// error stays on one output line.
pub fn one_line(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn truncate(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub fn pad(value: &str, width: usize) -> String {
    let len = value.chars().count();
    if len >= width {
        value.to_string()
    } else {
        format!("{}{}", value, " ".repeat(width - len))
    }
}

/// FNV-1a, used for stable shard and cache filenames.
pub fn fnv1a(value: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in value.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub fn env_flag(name: &str) -> bool {
    match std::env::var(name) {
        Ok(value) => matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => false,
    }
}

pub fn cache_root() -> PathBuf {
    if let Some(dir) = non_empty_env("FZPM_CACHE_DIR") {
        return dir;
    }
    if let Some(dir) = non_empty_env("XDG_CACHE_HOME") {
        return dir.join("fzpm");
    }
    if let Some(home) = non_empty_env("HOME") {
        return home.join(".cache").join("fzpm");
    }
    std::env::temp_dir().join(format!("fzpm-cache-{}", current_uid()))
}

fn non_empty_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[cfg(unix)]
unsafe extern "C" {
    fn geteuid() -> u32;
}

pub fn current_uid() -> u32 {
    #[cfg(unix)]
    unsafe {
        geteuid()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

pub fn is_root() -> bool {
    current_uid() == 0
}

/// Whether `path` is a regular file the invoking user can execute. `access`
/// follows symlinks and checks the actual permission instead of trusting the
/// mode bits alone, which can mark a file executable only for another user.
#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    if !path.is_file() {
        return false;
    }
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Resolve a command name to an executable on `PATH`, or accept an executable
/// path directly.
pub fn resolve_command(command: &str) -> Option<PathBuf> {
    if command.contains('/') {
        let path = PathBuf::from(command);
        return is_executable(&path).then_some(path);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(command))
        .find(|candidate| is_executable(candidate))
}

/// Whether `command` resolves to an executable.
pub fn command_exists(command: &str) -> bool {
    resolve_command(command).is_some()
}

pub fn stdout_is_terminal() -> bool {
    std::io::stdout().is_terminal()
}

pub fn color_enabled() -> bool {
    if env_flag("NO_COLOR") {
        return false;
    }
    if std::env::var("TERM").map(|t| t == "dumb").unwrap_or(false) {
        return false;
    }
    stdout_is_terminal()
}

pub fn paint(enabled: bool, code: &str, value: &str) -> String {
    if enabled {
        format!("\x1b[{code}m{value}\x1b[0m")
    } else {
        value.to_string()
    }
}

pub fn run_capture<S: AsRef<OsStr>>(program: S, args: &[String]) -> Result<Output> {
    run_capture_env(program, args, &[])
}

pub fn run_capture_env<S: AsRef<OsStr>>(
    program: S,
    args: &[String],
    envs: &[(&str, String)],
) -> Result<Output> {
    let program = program.as_ref();
    let cancel = crate::cancel::current();
    if let Some(token) = &cancel
        && token.is_cancelled()
    {
        return Err(AppError::new("refresh cancelled"));
    }

    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in envs {
        command.env(key, value);
    }
    // Only give a refresh command its own process group when a cancellation
    // token is active. Synchronous commands keep the terminal's process group
    // so Ctrl-C reaches them normally.
    #[cfg(unix)]
    if cancel.is_some() {
        use std::os::unix::process::CommandExt;
        command.process_group(0);

        // As a backstop for a hard fzpm death, make Linux deliver SIGKILL to
        // the refresh command when its parent thread goes away. The graceful
        // picker cancellation path still kills the whole process group.
        //
        // This only covers the process that `run_capture_env` spawns. The
        // parent-death setting is cleared for children of fork(2), so a helper
        // that forks (rather than execs) can leave grandchildren running after
        // a hard fzpm death; only the graceful `CancelToken` path kills the
        // whole group. It is also cleared when exec'ing a setuid/setgid binary,
        // so commands run through sudo are not covered (the picker refresh
        // deliberately never runs privileged commands).
        //
        // `PR_SET_PDEATHSIG` is bound to the thread that calls `spawn`, not to
        // the process: the child is killed when that specific thread exits.
        // `run_capture_env` blocks in `wait_with_output` until the child is
        // reaped, so the spawning thread cannot outlive it. Callers must keep
        // that same wait-in-the-spawning-thread shape; a fire-and-forget
        // spawn from a short-lived thread would kill the child while fzpm is
        // still running.
        #[cfg(target_os = "linux")]
        {
            let parent = std::process::id() as libc::pid_t;
            // SAFETY: the closure runs in the forked child between fork and
            // exec. It only calls async-signal-safe syscalls (`prctl`,
            // `getppid`, `_exit`) and captures a plain integer.
            unsafe {
                command.pre_exec(move || {
                    let _ = libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                    // Close the fork/prctl race: if the parent died in the
                    // meantime we were reparented and the death signal will
                    // never arrive.
                    if libc::getppid() != parent {
                        libc::_exit(1);
                    }
                    Ok(())
                });
            }
        }
    }

    let mut child = command.spawn().map_err(|e| {
        AppError::new(format!(
            "failed to run {}: {}",
            Path::new(program).display(),
            e
        ))
    })?;
    let pid = child.id();
    let _guard = match &cancel {
        Some(token) => match token.register(pid) {
            Some(guard) => Some(guard),
            None => {
                crate::cancel::kill_group(pid);
                let _ = child.kill();
                let _ = child.wait();
                return Err(AppError::new("refresh cancelled"));
            }
        },
        None => None,
    };

    child.wait_with_output().map_err(|e| {
        AppError::new(format!(
            "failed to run {}: {}",
            Path::new(program).display(),
            e
        ))
    })
}

/// Quote a string for display in a shell command line.
pub fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    let safe = value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_./:=@+%".contains(c));
    if safe {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

pub fn render_argv(argv: &[String]) -> String {
    argv.iter()
        .map(|a| shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

pub fn ensure_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_roundtrip() {
        assert_eq!(format_timestamp(0), "unknown");
        assert_eq!(format_timestamp(1_700_000_000), "2023-11-14 22:13 UTC");
    }

    #[test]
    fn sanitizing() {
        assert_eq!(sanitize_field(" a\tb\nc "), "a b c");
    }

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("neovim"), "neovim");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }
}

#[cfg(test)]
mod extra_tests {
    use super::*;

    #[test]
    fn mode_names_roundtrip() {
        assert_eq!(
            parse_mode_name("available"),
            Some(crate::cache::Mode::Available)
        );
        assert_eq!(
            parse_mode_name("installed"),
            Some(crate::cache::Mode::Installed)
        );
        assert_eq!(
            parse_mode_name("updates"),
            Some(crate::cache::Mode::Updates)
        );
        assert_eq!(parse_mode_name("nope"), None);
    }

    #[test]
    fn command_and_identity_helpers() {
        assert!(command_exists("/bin/sh"));
        assert!(command_exists("sh"));
        assert!(!command_exists("definitely-not-a-real-command-fzpm"));
        assert!(!command_exists("/definitely/not/a/real/path"));
        let _ = current_uid();
        let _ = is_root();
        let _ = home_dir();
        let _ = env_flag("FZPM_DEFINITELY_NOT_SET");
    }

    #[cfg(unix)]
    #[test]
    fn command_resolution_requires_an_executable_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("kitty");
        let plain = dir.path().join("plain");
        std::fs::write(&executable, "#!/bin/sh\n").unwrap();
        std::fs::write(&plain, "not a program").unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();

        let executable = executable.to_string_lossy().into_owned();
        let plain = plain.to_string_lossy().into_owned();
        assert_eq!(
            resolve_command(&executable),
            Some(PathBuf::from(&executable))
        );
        assert!(resolve_command(&plain).is_none());
        assert!(command_exists(&executable));
        assert!(!command_exists(&plain));
    }

    #[test]
    fn count_labels_use_the_singular_only_for_one() {
        assert_eq!(count_label(0, "package", "packages"), "0 packages");
        assert_eq!(count_label(1, "package", "packages"), "1 package");
        assert_eq!(count_label(2, "package", "packages"), "2 packages");
    }

    #[test]
    fn parallel_map_preserves_input_order() {
        let items: Vec<usize> = (0..257).collect();
        let mapped = parallel_map(&items, |value| value * 2);
        let expected: Vec<usize> = items.iter().map(|value| value * 2).collect();
        assert_eq!(mapped, expected);

        let empty: &[usize] = &[];
        assert!(parallel_map(empty, |value| *value).is_empty());
        assert_eq!(parallel_map(&[7], |value| *value + 1), vec![8]);
    }

    #[test]
    fn one_line_strips_control_characters() {
        assert_eq!(
            one_line("a\u{1b}[31mred\u{1b}[0m\tb\nc"),
            "a [31mred [0m b c"
        );
    }

    #[test]
    fn padding_truncating_and_colors() {
        assert_eq!(pad("abc", 2), "abc");
        assert_eq!(pad("abc", 5), "abc  ");
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 4), "abc");
        assert_eq!(truncate("anything", 0), "…");
        assert_eq!(fnv1a("abc"), fnv1a("abc"));
        assert_ne!(fnv1a("abc"), fnv1a("abd"));
        assert_eq!(paint(false, "1", "x"), "x");
        assert_eq!(paint(true, "1", "x"), "\x1b[1mx\x1b[0m");
        let _ = color_enabled();
        let _ = stdout_is_terminal();
        assert_eq!(safe_print(""), ());
        assert_eq!(safe_println(format_args!("test")), ());
    }

    #[test]
    fn timestamps_handle_edges() {
        assert_eq!(format_timestamp(-1), "unknown");
        assert_eq!(format_timestamp(1), "1970-01-01 00:00 UTC");
        let future = format_timestamp(4_102_444_800); // 2100-01-01
        assert!(future.starts_with("2100-01-01"), "{future}");
    }
}
