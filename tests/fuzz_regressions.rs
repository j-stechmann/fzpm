// SPDX-License-Identifier: GPL-2.0-only

//! Deterministic, always-on fuzz regression tests.
//!
//! These run with a plain `cargo test` and do not require nightly or
//! cargo-fuzz. The `fuzz/` directory contains the coverage-guided libFuzzer
//! targets; this file makes the same parser invariants part of CI and catches
//! regressions even when the dedicated fuzzing job is not running.

use std::collections::HashMap;

use clap::Parser;
use fzpm::backend::{apt, aur, dnf, flatpak, pacman};
use fzpm::cache::{CacheMeta, parse_index_line};
use fzpm::cli::Cli;
use fzpm::model::{BackendId, Package, Status};
use fzpm::util::{
    format_timestamp, pad, parse_mode_name, render_argv, sanitize_field, shell_quote, truncate,
};

/// Small deterministic PRNG so failures are reproducible without adding a
/// dependency. The constants are from xorshift64*.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn bytes(&mut self, max_len: usize) -> Vec<u8> {
        let len = (self.next() as usize) % (max_len + 1);
        (0..len).map(|_| self.next() as u8).collect()
    }

    fn text(&mut self, max_len: usize) -> String {
        let bytes = self.bytes(max_len);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

fn exercise_all(data: &str) {
    let desc = pacman::parse_desc(data);
    let _ = desc.get_one("NAME");
    let _ = desc.get_all("DEPENDS");
    let _ = desc.get_u64("CSIZE");
    let _ = desc.get_i64("BUILDDATE");
    let _ = pacman::parse_updates(data);
    let _ = pacman::parse_db_bytes(data.as_bytes());

    let stanzas = apt::parse_stanzas(data);
    for stanza in &stanzas {
        for key in stanza.keys() {
            assert!(!key.is_empty());
        }
    }
    assert_eq!(stanzas, apt::parse_stanzas(data));
    let _ = apt::parse_candidates(data);
    let updates = apt::parse_updates(data);
    let mut names: Vec<&str> = updates.iter().map(|p| p.name.as_str()).collect();
    let before = names.len();
    names.sort();
    names.dedup();
    assert_eq!(before, names.len());

    let installed = dnf::parse_installed_map(data);
    let _ = dnf::parse_available_rows(data, &installed);
    let _ = dnf::parse_installed_rows(data);
    let _ = dnf::parse_update_rows(data, &installed);

    let installed = HashMap::new();
    let _ = aur::parse_list_output(data, false, &installed);
    let _ = aur::parse_list_output(data, true, &installed);
    let _ = aur::parse_updates_output(data, &installed);
    let _ = flatpak::parse_installed_apps(data);
    let _ = flatpak::parse_available_refs(data);
    let _ = flatpak::parse_installed_apps_json(data);
    let _ = flatpak::parse_available_refs_json(data);
    let _ = flatpak::installation_scopes_from_json(data);

    if let Some(pkg) = Package::from_record(data) {
        let record = pkg.record_line();
        assert_eq!(record.split('\t').count(), 19);
        let again = Package::from_record(&record).expect("record roundtrip");
        assert_eq!(again.key, pkg.key);
        assert_eq!(again.status, pkg.status);
        let _ = again.display();
        let _ = again.index_line();
        let _ = again.source_label();
        let summary = again.summary_line();
        assert_eq!(summary.lines().count(), 1, "{summary:?}");
        assert!(!summary.chars().any(char::is_control), "{summary:?}");
    }
    if let Some(status) = Status::parse(data) {
        assert_eq!(Status::parse(&status.code()), Some(status));
    }
    if let Some(entry) = parse_index_line(data) {
        assert!(!entry.key.is_empty());
    }
    let _ = serde_json::from_slice::<CacheMeta>(data.as_bytes());
    let _ = serde_json::from_slice::<Vec<fzpm::model::BackendStat>>(data.as_bytes());

    let _ = parse_mode_name(data);
    let cleaned = sanitize_field(data);
    assert!(!cleaned.contains(['\t', '\n', '\r', '\u{1f}']));
    assert!(truncate(data, 10).chars().count() <= 10);
    assert!(pad(data, 20).chars().count() >= data.chars().count());
    let _ = shell_quote(data);
    let _ = render_argv(&[data.to_string(), shell_quote(data)]);
    let _ = format_timestamp(data.len() as i64);
    let _ = BackendId::parse(data);
}

#[test]
fn random_inputs_never_panic() {
    let mut rng = Rng::new(0xf2_0000_0000_0001);
    for i in 0..5_000 {
        let text = rng.text(256);
        exercise_all(&text);

        // Also exercise arbitrary binary data through the archive parser and
        // the byte-oriented entry point.
        let raw = rng.bytes(512);
        let _ = pacman::parse_db_bytes(&raw);
        if i % 97 == 0 {
            // Occasionally throw valid UTF-8 with multi-byte characters at
            // the code points that used to be dangerous for field splitting.
            exercise_all("a\tb\nc\r\n\u{1f}é\u{1f}\u{1f}\0");
        }
    }
}

#[test]
fn cli_never_panics_on_random_arguments() {
    let mut rng = Rng::new(0xc11_5eed);
    for _ in 0..2_000 {
        let text = rng.text(96);
        let mut args = vec!["fzpm".to_string()];
        for arg in text.split(['\n', '\0']).take(32) {
            if !arg.is_empty() {
                args.push(arg.to_string());
            }
        }
        if let Ok(cli) = Cli::try_parse_from(&args) {
            let _ = cli.backend.len();
            let _ = cli.refresh_timeout;
        }
    }
}

#[test]
fn dnf5_tab_output_is_understood() {
    // dnf5 only expands real tab/newline characters in --qf; the old literal
    // `\\t` text produced one giant field and silently lost every package.
    let installed = dnf::parse_installed_map("bash\t5.3-1.fc45\nzstd\t1.5-1\n");
    assert_eq!(
        installed.get("bash").map(String::as_str),
        Some("5.3-1.fc45")
    );

    let rows = dnf::parse_available_rows(
        "bash\t5.3-2.fc45\tShell\tfedora\t100\t200\thttps://example\tMIT\tx86_64\n",
        &installed,
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name, "bash");
    assert_eq!(rows[0].status, Status::Installed);

    let installed_rows =
        dnf::parse_installed_rows("bash\t5.3-1.fc45\tShell\t200\thttps://example\tMIT\tx86_64\n");
    assert_eq!(installed_rows.len(), 1);
    assert_eq!(installed_rows[0].version, "5.3-1.fc45");

    let updates = dnf::parse_update_rows("bash.x86_64\t5.3-2.fc45\tupdates\n", &installed);
    assert_eq!(updates.len(), 1);
    assert_eq!(
        updates[0].status,
        Status::Upgrade {
            from: "5.3-1.fc45".into()
        }
    );
}

#[test]
fn pacman_database_formats_are_robust() {
    // Valid gzip, zstd and plain tar seeds are also used by the libFuzzer
    // target; here we check the parser accepts each and rejects garbage.
    for name in ["gzip.tar.gz", "zstd.tar.zst", "plain.tar"] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("fuzz/corpus/fuzz_pacman_db")
            .join(name);
        let bytes = std::fs::read(&path).expect("seed file");
        let entries = pacman::parse_db_bytes(&bytes).expect("valid database");
        assert!(!entries.is_empty(), "{name}");
        assert_eq!(entries[0].get_one("NAME").as_deref(), Some("seed"));
    }
    assert!(pacman::parse_db_bytes(b"not a database").is_err());
    assert!(pacman::parse_db_bytes(&[]).is_err());
}

#[test]
fn cache_meta_rejects_and_accepts_without_panicking() {
    let valid = br#"{"version":8,"mode":"available","updated_at":1,"count":2,"generation":"g","backends":[]}"#;
    let meta: CacheMeta = serde_json::from_slice(valid).expect("valid meta");
    assert_eq!(meta.count, 2);
    assert!(serde_json::from_slice::<CacheMeta>(br#"{"version":"nope"}"#).is_err());
    assert!(serde_json::from_slice::<CacheMeta>(b"").is_err());
}
