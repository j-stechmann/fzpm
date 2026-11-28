// SPDX-License-Identifier: GPL-2.0-only

#![no_main]

use clap::Parser;
use fzpm::cli::Cli;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let mut args = vec!["fzpm".to_string()];
    for arg in text.split(['\n', '\0']).take(64) {
        if !arg.is_empty() {
            args.push(arg.to_string());
        }
    }
    // Clap may reject anything; it must never panic or abort on user input.
    if let Ok(cli) = Cli::try_parse_from(&args) {
        let _ = cli.yes;
        let _ = cli.dry_run;
        let _ = cli.json;
        let _ = cli.no_refresh;
        let _ = cli.refresh_timeout;
        let _ = cli.backend.len();
    }
});
