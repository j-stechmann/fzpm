// SPDX-License-Identifier: GPL-2.0-only

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let candidates = fzpm::backend::apt::parse_candidates(&text);
    for (name, (version, suite)) in candidates {
        assert!(!name.is_empty());
        assert!(!version.is_empty(), "{name} {version} {suite}");
    }
    let updates = fzpm::backend::apt::parse_updates(&text);
    // `apt list --upgradable` is deduplicated by package name.
    let mut names: Vec<&str> = updates.iter().map(|p| p.name.as_str()).collect();
    let before = names.len();
    names.sort();
    names.dedup();
    assert_eq!(before, names.len(), "duplicate update rows survived");
});
