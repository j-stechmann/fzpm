// SPDX-License-Identifier: GPL-2.0-only

//! Launch fzpm inside a terminal emulator when a desktop entry starts it
//! without a TTY.
//!
//! The launcher is intentionally tiny: it reads a cached terminal invocation,
//! spawns it detached, then refreshes the cache in the same process while the
//! window opens. There is no shell wrapper and no second fzpm process.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::util::{cache_root, resolve_command};

const CACHE_VERSION: u32 = 1;
const CACHE_FILE: &str = "terminal";
const CACHE_TMP: &str = "terminal.tmp";

/// A concrete terminal invocation, e.g. `["kitty", "-e"]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Terminal {
    argv: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct CacheEntry {
    v: u32,
    argv: Vec<String>,
}

/// Fallback terminals probed in order. `xdg-terminal-exec` is handled
/// separately through `--print-cmd`, which resolves the concrete terminal
/// without opening a window.
const BUILTIN: &[&str] = &[
    "ghostty",
    "kitty",
    "alacritty",
    "foot",
    "wezterm",
    "konsole",
    "gnome-terminal",
    "xfce4-terminal",
    "terminator",
    "mate-terminal",
    "urxvt",
    "xterm",
    "st",
];

impl Terminal {
    fn new(argv: Vec<String>) -> Option<Self> {
        resolve_command(argv.first()?)?;
        Some(Self { argv })
    }

    fn name(&self) -> &str {
        self.argv[0].rsplit('/').next().unwrap_or(&self.argv[0])
    }
}

/// The argument a terminal needs before the command it should run.
fn suffix_for(program: &str) -> &'static [&'static str] {
    match program.rsplit('/').next().unwrap_or(program) {
        "xdg-terminal-exec" => &[],
        "ghostty" | "alacritty" | "konsole" | "urxvt" | "xterm" | "st" => &["-e"],
        "wezterm" => &["start", "--"],
        "kitty" | "foot" => &[],
        "gnome-terminal" | "mate-terminal" => &["--"],
        "xfce4-terminal" => &["--execute"],
        "terminator" => &["-x"],
        _ => &["-e"],
    }
}

fn split_words(value: &OsStr) -> Vec<String> {
    value
        .to_string_lossy()
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

/// Append the part of `suffix` that `argv` does not already end with, so an
/// exec argument already present in `$TERMINAL` (for example
/// `alacritty -e`) is not doubled.
fn push_suffix(argv: &mut Vec<String>, suffix: &[&str]) {
    let mut keep = suffix.len().min(argv.len());
    while keep > 0 {
        let start = argv.len() - keep;
        if argv[start..]
            .iter()
            .zip(&suffix[..keep])
            .all(|(word, expected)| word.as_str() == *expected)
        {
            break;
        }
        keep -= 1;
    }
    argv.extend(suffix[keep..].iter().map(|arg| (*arg).to_string()));
}

/// `--print-cmd` was added in `xdg-terminal-exec` 0.13.0. Older releases
/// treat it as an unknown option, discard it, and then exec the terminal with
/// no command, which opens a window (or blocks) during detection. The packaged
/// implementation is a shell script, so only run it when it advertises the
/// option; an unreadable file is treated as unsupported rather than risking
/// that side effect.
fn supports_print_cmd(path: &Path) -> bool {
    const NEEDLE: &[u8] = b"--print-cmd";
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    bytes.windows(NEEDLE.len()).any(|window| window == NEEDLE)
}

/// An explicit terminal from the environment. `FZPM_TERMINAL` takes precedence
/// over `TERMINAL`; both are command lines and get the terminal's usual exec
/// argument appended, matching the shell launcher this replaced.
fn env_terminal() -> Option<Terminal> {
    for name in ["FZPM_TERMINAL", "TERMINAL"] {
        let Some(value) = std::env::var_os(name) else {
            continue;
        };
        if let Some(terminal) = command_line_terminal(&value) {
            return Some(terminal);
        }
    }
    None
}

/// Turn a terminal command line into an invocation, appending the program's
/// exec argument unless the command line already ends with it.
fn command_line_terminal(value: &OsStr) -> Option<Terminal> {
    let mut argv = split_words(value);
    let program = argv.first()?.clone();
    resolve_command(&program)?;
    push_suffix(&mut argv, suffix_for(&program));
    Some(Terminal { argv })
}

fn parse_print_cmd(stdout: &[u8]) -> Vec<String> {
    stdout
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .filter_map(|line| std::str::from_utf8(line).ok().map(str::to_string))
        .collect()
}

/// A command passed to `xdg-terminal-exec --print-cmd` so the printed
/// invocation includes the terminal's exec argument. It is removed before the
/// result is cached.
const PRINT_CMD_PROBE: &str = "__fzpm_print_cmd_probe__";

/// Drop the probe command (and anything after it), leaving the terminal
/// invocation that should precede the command.
fn strip_print_cmd_probe(mut argv: Vec<String>) -> Option<Vec<String>> {
    let position = argv.iter().position(|arg| arg == PRINT_CMD_PROBE)?;
    argv.truncate(position);
    Some(argv)
}

/// Ask `xdg-terminal-exec` which terminal it would use, without launching it.
///
/// `--print-cmd` only emits the terminal's exec argument (`-e`, `--`, ...)
/// when it is also given the command to run, so pass a probe and strip it
/// afterwards. Without the exec argument the launch works for terminals that
/// accept a bare command (kitty, foot) but fails for those that need a
/// separator (alacritty, gnome-terminal, xterm, ...).
fn xte_terminal() -> Option<Terminal> {
    let path = resolve_command("xdg-terminal-exec")?;
    if !supports_print_cmd(&path) {
        return None;
    }
    let output = Command::new(&path)
        .arg("--print-cmd")
        .arg(PRINT_CMD_PROBE)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Terminal::new(strip_print_cmd_probe(parse_print_cmd(&output.stdout))?)
}

fn builtin_terminal() -> Option<Terminal> {
    for program in BUILTIN {
        if resolve_command(program).is_none() {
            continue;
        }
        let mut argv = vec![(*program).to_string()];
        push_suffix(&mut argv, suffix_for(program));
        return Some(Terminal { argv });
    }
    None
}

fn detect() -> Option<Terminal> {
    xte_terminal().or_else(builtin_terminal)
}

fn cache_path() -> PathBuf {
    cache_root().join(CACHE_FILE)
}

fn read_cache() -> Option<Terminal> {
    let text = std::fs::read_to_string(cache_path()).ok()?;
    let entry: CacheEntry = serde_json::from_str(&text).ok()?;
    if entry.v != CACHE_VERSION {
        return None;
    }
    let terminal = Terminal::new(entry.argv)?;
    // An older cache that points at the resolver would re-run its shell.
    if terminal.name() == "xdg-terminal-exec" {
        return None;
    }
    Some(terminal)
}

fn write_cache(terminal: &Terminal) {
    let root = cache_root();
    if std::fs::create_dir_all(&root).is_err() {
        return;
    }
    let entry = CacheEntry {
        v: CACHE_VERSION,
        argv: terminal.argv.clone(),
    };
    let Ok(data) = serde_json::to_vec(&entry) else {
        return;
    };
    // A per-process temp name keeps concurrent writers from contending for the
    // same candidate. `write_atomic_bytes` creates the temp with O_EXCL and
    // renames it into place, so a leftover only forces the suffixed-candidate
    // fallback; it is never truncated or reused.
    let tmp = root.join(format!("{CACHE_TMP}.{}", std::process::id()));
    let path = root.join(CACHE_FILE);
    let _ = crate::cache::write_atomic_bytes(&tmp, &path, &data);
}

/// Spawn the terminal running this same binary with the original arguments,
/// detached from the launcher's session.
fn spawn(terminal: &Terminal, original: &[OsString]) -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let mut command = Command::new(&terminal.argv[0]);
    command.args(&terminal.argv[1..]).arg(exe);

    let has_hold = original
        .iter()
        .skip(1)
        .take_while(|arg| arg.to_string_lossy() != "--")
        .any(|arg| arg.to_string_lossy() == "--hold");
    if !has_hold {
        command.arg("--hold");
    }
    command.args(original.iter().skip(1));

    command
        .env("FZPM_TERMINAL_CHILD", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // A new session keeps the terminal alive after the launcher exits and
        // out of reach of any process-group teardown from the desktop.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
    }

    command.spawn()?;
    Ok(())
}

fn notify(message: &str) {
    let _ = Command::new("notify-send")
        .args(["-a", "fzpm", "fzpm", message])
        .status();
}

fn report(message: &str) {
    if Command::new("notify-send")
        .args(["-a", "fzpm", "fzpm", message])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
    {
        return;
    }
    let text = format!("--text={message}");
    if Command::new("zenity")
        .args(["--error", "--title=fzpm", text.as_str()])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
    {
        return;
    }
    eprintln!("fzpm: {message}");
}

/// Open a terminal running fzpm, then exit. Never returns.
pub fn launch() -> ! {
    let original: Vec<OsString> = std::env::args_os().collect();

    if let Some(terminal) = env_terminal()
        && spawn(&terminal, &original).is_ok()
    {
        std::process::exit(0);
    }

    if let Some(cached) = read_cache()
        && spawn(&cached, &original).is_ok()
    {
        if let Some(detected) = detect()
            && detected != cached
        {
            write_cache(&detected);
            if detected.name() != cached.name() {
                notify(&format!(
                    "terminal change detected; next launch will use {}",
                    detected.name()
                ));
            }
        }
        std::process::exit(0);
    }

    match detect() {
        Some(terminal) => match spawn(&terminal, &original) {
            Ok(()) => {
                write_cache(&terminal);
                std::process::exit(0);
            }
            Err(err) => {
                report(&format!("could not start {}: {err}", terminal.name()));
                std::process::exit(1);
            }
        },
        None => {
            report("no terminal emulator found; set $TERMINAL or install xdg-terminal-exec");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_print_cmd_lines() {
        assert_eq!(parse_print_cmd(b"kitty\n-e\n"), vec!["kitty", "-e"]);
        assert_eq!(parse_print_cmd(b"foot\n"), vec!["foot"]);
        assert!(parse_print_cmd(b"\n").is_empty());
    }

    #[test]
    fn suffix_table_matches_terminals() {
        assert!(suffix_for("kitty").is_empty());
        assert!(suffix_for("xdg-terminal-exec").is_empty());
        assert_eq!(suffix_for("gnome-terminal"), &["--"][..]);
        assert_eq!(suffix_for("wezterm"), &["start", "--"][..]);
        assert_eq!(suffix_for("xfce4-terminal"), &["--execute"][..]);
        assert_eq!(suffix_for("/usr/bin/alacritty"), &["-e"][..]);
        assert_eq!(suffix_for("unknown-terminal"), &["-e"][..]);
    }

    #[test]
    fn suffix_is_not_duplicated() {
        let mut argv = vec!["alacritty".to_string(), "-e".to_string()];
        push_suffix(&mut argv, &["-e"]);
        assert_eq!(argv, vec!["alacritty", "-e"]);

        let mut argv = vec!["wezterm".to_string(), "start".to_string()];
        push_suffix(&mut argv, &["start", "--"]);
        assert_eq!(argv, vec!["wezterm", "start", "--"]);

        let mut argv = vec![
            "ghostty".to_string(),
            "--class".to_string(),
            "fzpm".to_string(),
        ];
        push_suffix(&mut argv, &["-e"]);
        assert_eq!(argv, vec!["ghostty", "--class", "fzpm", "-e"]);
    }

    #[test]
    fn print_cmd_probe_is_stripped_from_the_prefix() {
        let with_exec = vec![
            "alacritty".to_string(),
            "-e".to_string(),
            PRINT_CMD_PROBE.to_string(),
        ];
        assert_eq!(
            strip_print_cmd_probe(with_exec).unwrap(),
            vec!["alacritty", "-e"]
        );

        let without_exec = vec!["kitty".to_string(), PRINT_CMD_PROBE.to_string()];
        assert_eq!(strip_print_cmd_probe(without_exec).unwrap(), vec!["kitty"]);

        assert!(strip_print_cmd_probe(vec!["kitty".to_string()]).is_none());
    }

    #[test]
    fn only_uses_resolvers_that_support_print_cmd() {
        let dir = tempfile::tempdir().unwrap();
        let supported = dir.path().join("xdg-terminal-exec");
        std::fs::write(&supported, "#!/bin/sh\n# --print-cmd\nexit 0\n").unwrap();
        assert!(supports_print_cmd(&supported));

        let old = dir.path().join("old");
        std::fs::write(&old, "#!/bin/sh\nexit 0\n").unwrap();
        assert!(!supports_print_cmd(&old));

        assert!(!supports_print_cmd(&dir.path().join("missing")));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_non_executable_programs() {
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
        assert!(Terminal::new(vec![executable]).is_some());
        assert!(Terminal::new(vec![plain]).is_none());
    }

    #[test]
    fn cache_entry_round_trips() {
        let entry = CacheEntry {
            v: CACHE_VERSION,
            argv: vec!["kitty".into(), "-e".into()],
        };
        let encoded = serde_json::to_string(&entry).unwrap();
        let decoded: CacheEntry = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.v, CACHE_VERSION);
        assert_eq!(decoded.argv, entry.argv);
    }
}
