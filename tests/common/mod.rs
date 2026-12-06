// SPDX-License-Identifier: GPL-2.0-only

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use flate2::Compression;
use flate2::write::GzEncoder;
use tempfile::TempDir;

pub struct TestEnv {
    pub dir: TempDir,
    pub db: PathBuf,
    pub cache: PathBuf,
    pub bin: PathBuf,
    pub log: PathBuf,
    pub pacman_conf: PathBuf,
    pub slq_path: PathBuf,
    pub qu_path: PathBuf,
    sync: RefCell<HashMap<String, Vec<SyncPkg>>>,
    repo_order: RefCell<Vec<String>>,
    updates: RefCell<Vec<(String, String, String)>>,
}

struct SyncPkg {
    name: String,
    version: String,
    desc: String,
    deps: Vec<String>,
}

impl TestEnv {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("db");
        let cache = dir.path().join("cache");
        let bin = dir.path().join("bin");
        let log = dir.path().join("invocations.log");
        let pacman_conf = dir.path().join("pacman.conf");
        let slq_path = dir.path().join("slq.txt");
        let qu_path = dir.path().join("qu.txt");
        fs::create_dir_all(db.join("sync")).unwrap();
        fs::create_dir_all(db.join("local")).unwrap();
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&bin).unwrap();
        fs::write(&log, "").unwrap();
        Self {
            dir,
            db,
            cache,
            bin,
            log: log.clone(),
            pacman_conf,
            slq_path,
            qu_path,
            sync: RefCell::new(HashMap::new()),
            repo_order: RefCell::new(Vec::new()),
            updates: RefCell::new(Vec::new()),
        }
    }

    pub fn add_sync(&self, repo: &str, name: &str, version: &str, desc: &str) {
        self.add_sync_deps(repo, name, version, desc, &[]);
    }

    pub fn add_sync_deps(&self, repo: &str, name: &str, version: &str, desc: &str, deps: &[&str]) {
        self.sync
            .borrow_mut()
            .entry(repo.to_string())
            .or_default()
            .push(SyncPkg {
                name: name.to_string(),
                version: version.to_string(),
                desc: desc.to_string(),
                deps: deps.iter().map(|s| s.to_string()).collect(),
            });
    }

    pub fn add_installed(&self, name: &str, version: &str, desc: &str) {
        let dir = self.db.join("local").join(format!("{name}-{version}"));
        fs::create_dir_all(&dir).unwrap();
        let body = format!(
            "%NAME%\n{name}\n\n%VERSION%\n{version}\n\n%DESC%\n{desc}\n\n%URL%\nhttps://example.com/{name}\n\n%SIZE%\n4096\n\n%ARCH%\nx86_64\n\n%DEPENDS%\nglibc\n\n%REASON%\n1\n\n%INSTALLDATE%\n1700000000\n"
        );
        fs::write(dir.join("desc"), body).unwrap();
    }

    pub fn add_update(&self, name: &str, from: &str, to: &str) {
        self.updates
            .borrow_mut()
            .push((name.to_string(), from.to_string(), to.to_string()));
    }

    /// Make the fake managers report that no updates remain.
    pub fn clear_updates(&self) {
        self.updates.borrow_mut().clear();
    }

    pub fn write_sync(&self) {
        let sync = self.sync.borrow();
        for (repo, packages) in sync.iter() {
            let path = self.db.join("sync").join(format!("{repo}.db"));
            let file = fs::File::create(&path).unwrap();
            let encoder = GzEncoder::new(file, Compression::default());
            let mut builder = tar::Builder::new(encoder);
            for pkg in packages {
                let mut body = format!(
                    "%FILENAME%\n{}-{}-x86_64.pkg.tar.zst\n\n%NAME%\n{}\n\n%VERSION%\n{}\n\n%DESC%\n{}\n\n%CSIZE%\n1234\n\n%ISIZE%\n5678\n\n%URL%\nhttps://example.com/{}\n\n%ARCH%\nx86_64\n\n%BUILDDATE%\n1700000000\n\n%PACKAGER%\nTest <test@example.com>\n\n%LICENSE%\nMIT\n",
                    pkg.name, pkg.version, pkg.name, pkg.version, pkg.desc, pkg.name
                );
                if !pkg.deps.is_empty() {
                    body.push_str("\n%DEPENDS%\n");
                    body.push_str(&pkg.deps.join("\n"));
                    body.push('\n');
                }
                let mut header = tar::Header::new_gnu();
                header.set_size(body.len() as u64);
                header.set_mode(0o644);
                header.set_mtime(1_700_000_000);
                header.set_cksum();
                builder
                    .append_data(
                        &mut header,
                        format!("{}-{}/desc", pkg.name, pkg.version),
                        body.as_bytes(),
                    )
                    .unwrap();
            }
            builder.finish().unwrap();
        }

        let mut conf = format!(
            "[options]\nDBPath = {}\nArchitecture = auto\n\n",
            self.db.display()
        );
        for repo in self.repo_order.borrow().iter() {
            conf.push_str(&format!("[{repo}]\nServer = file:///tmp\n\n"));
        }
        fs::write(&self.pacman_conf, conf).unwrap();

        // What the fake pacman reports for `-Slq`: package names (the
        // package manager's package identities).
        let mut names: Vec<String> = sync
            .values()
            .flat_map(|packages| packages.iter().map(|pkg| pkg.name.clone()))
            .collect();
        names.sort();
        names.dedup();
        fs::write(&self.slq_path, names.join("\n") + "\n").unwrap();

        // What the fake pacman reports for `-Qu`.
        let updates = self
            .updates
            .borrow()
            .iter()
            .map(|(name, from, to)| format!("{name} {from} -> {to}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(
            &self.qu_path,
            if updates.is_empty() {
                String::new()
            } else {
                updates + "\n"
            },
        )
        .unwrap();
    }

    pub fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.bin.join(name);
        fs::write(&path, body).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
        path
    }

    pub fn pacman_script(&self) -> PathBuf {
        self.script(
            "pacman",
            r#"#!/bin/sh
case "$1" in
  -Slq) echo "pacman $*" >> "$FZPM_TEST_LOG"; cat "$FZPM_TEST_SL" 2>/dev/null; exit 0 ;;
  -Sp|-Si) exit 0 ;;
  -Sii)
    for last; do :; done
    printf 'Repository      : extra\nName            : %s\nVersion         : 0.0-1\nDescription     : fake pacman stanza\nDepends On      : glibc\n' "$last"
    exit 0
    ;;
  -Qi)
    for last; do :; done
    printf 'Name            : %s\nVersion         : 0.0-1\nInstalled Size  : 1.00 MiB\n' "$last"
    exit 0
    ;;
  -Qu) echo "pacman $*" >> "$FZPM_TEST_LOG"; cat "$FZPM_TEST_QU" 2>/dev/null; exit 0 ;;
esac
echo "pacman $*" >> "$FZPM_TEST_LOG"
exit 0
"#,
        )
    }

    /// Fake `checkupdates` for the pacman backend. It links the test
    /// database into the scratch directory and returns `exit_code`:
    /// 0 = updates, 2 = none, anything else = failure.
    pub fn checkupdates_script(&self, exit_code: &str) -> PathBuf {
        self.script(
            "checkupdates",
            &format!(
                r#"#!/bin/sh
echo "checkupdates $*" >> "$FZPM_TEST_LOG"
mkdir -p "$CHECKUPDATES_DB"
ln -sfn "$FZPM_TEST_DB/local" "$CHECKUPDATES_DB/local"
ln -sfn "$FZPM_TEST_DB/sync" "$CHECKUPDATES_DB/sync"
exit {exit_code}
"#
            ),
        )
    }

    pub fn aur_script(&self) -> PathBuf {
        self.script(
            "paru",
            r#"#!/bin/sh
echo "paru $*" >> "$FZPM_TEST_LOG"
case "$1" in
  -Sl)
    sleep 1
    echo "aur slow-aur 1.0"
    ;;
  -Qua)
    exit 1
    ;;
esac
exit 0
"#,
        )
    }

    pub fn fake_fzf_script(&self) -> PathBuf {
        self.script(
            "fake-fzf",
            r#"#!/bin/sh
echo "fzf $*" >> "$FZPM_TEST_LOG"
snapshot_watch=
if [ -n "${FZPM_TEST_SNAPSHOT:-}" ]; then
  (
    i=0
    while [ "$i" -lt 300 ]; do
      if [ -f "${FZPM_RELOAD_FILE:-}" ]; then
        cp "$FZPM_RELOAD_FILE" "$FZPM_TEST_SNAPSHOT" 2>/dev/null && exit 0
      fi
      sleep 0.01
      i=$((i + 1))
    done
  ) &
  snapshot_watch=$!
fi
: > "$FZPM_TEST_INPUT"
while IFS= read -r line; do
  printf '%s\n' "$(date +%s%N)" >> "$FZPM_TEST_TIMING"
  printf '%s\n' "$line" >> "$FZPM_TEST_INPUT"
done
if [ -n "$FZPM_TEST_SELECT" ]; then
  for key in $FZPM_TEST_SELECT; do
    awk -F '\t' -v k="$key" '$NF==k {print; exit}' "$FZPM_TEST_INPUT"
  done
fi
if [ -n "$snapshot_watch" ]; then
  wait "$snapshot_watch" 2>/dev/null || true
fi
exit 0
"#,
        )
    }

    pub fn apply_env(&self, command: &mut Command) {
        command
            .env("FZPM_CACHE_DIR", &self.cache)
            .env("FZPM_DB_PATH", &self.db)
            .env("FZPM_PACMAN_CONF", &self.pacman_conf)
            .env("FZPM_TEST_SL", &self.slq_path)
            .env("FZPM_TEST_QU", &self.qu_path)
            .env("FZPM_BACKENDS", "pacman")
            .env("FZPM_PACMAN_CMD", self.bin.join("pacman"))
            .env("FZPM_CHECKUPDATES_CMD", self.bin.join("checkupdates"))
            .env("FZPM_NO_SUDO", "1")
            .env("FZPM_CONFIRM", "0")
            .env("FZPM_TEST_DB", &self.db)
            .env("FZPM_TEST_LOG", &self.log)
            .env("NO_COLOR", "1")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.bin.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            );
    }

    pub fn command(&self) -> Command {
        self.write_sync();
        let mut command = Command::new(env!("CARGO_BIN_EXE_fzpm"));
        self.apply_env(&mut command);
        command
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.command()
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("run fzpm")
    }

    pub fn run_with_env(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let mut command = self.command();
        command.args(args);
        for (key, value) in envs {
            command.env(key, value);
        }
        command.stdin(Stdio::null()).output().expect("run fzpm")
    }

    pub fn log_contents(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }

    pub fn clear_log(&self) {
        fs::write(&self.log, "").unwrap();
    }
}

pub fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

pub fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

pub fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "command failed: status={:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        stdout(output),
        stderr(output)
    );
}

pub fn json_array(output: &Output) -> serde_json::Value {
    let text = stdout(output);
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("invalid JSON ({e}):\n{text}\nstderr:\n{}", stderr(output)))
}

pub fn write_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

#[allow(dead_code)]
pub fn has_program(name: &str) -> bool {
    std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .any(|dir| Path::new(dir).join(name).is_file())
}

pub fn read_timing(path: &Path) -> Vec<(u128, usize)> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut entries = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let ns: u128 = line.trim().parse().unwrap_or(0);
        entries.push((ns, idx));
    }
    entries
}

/// Build a BTreeMap from the JSON array for stable assertions.
pub fn by_name(value: &serde_json::Value) -> BTreeMap<String, Vec<serde_json::Value>> {
    let mut map: BTreeMap<String, Vec<serde_json::Value>> = BTreeMap::new();
    for item in value.as_array().expect("array") {
        let name = item["name"].as_str().unwrap_or_default().to_string();
        map.entry(name).or_default().push(item.clone());
    }
    map
}

pub fn touch(path: &Path) {
    let mut file = fs::File::create(path).unwrap();
    file.write_all(b"").unwrap();
}
