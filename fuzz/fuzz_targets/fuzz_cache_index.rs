// SPDX-License-Identifier: GPL-2.0-only

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let line = String::from_utf8_lossy(data);
    if let Some(entry) = fzpm::cache::parse_index_line(&line) {
        assert!(!entry.key.is_empty());
        assert!(entry.line.ends_with(&entry.key));
    }
});
