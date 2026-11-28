// SPDX-License-Identifier: GPL-2.0-only

#![no_main]

use std::collections::HashMap;

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    // Exercise all three dnf parsers with the same bytes so the fuzzer can
    // find format assumptions that differ between dnf4 and dnf5.
    let installed = fzpm::backend::dnf::parse_installed_map(&text);
    let available = fzpm::backend::dnf::parse_available_rows(&text, &installed);
    let installed_rows = fzpm::backend::dnf::parse_installed_rows(&text);
    let updates = fzpm::backend::dnf::parse_update_rows(&text, &installed);
    for pkg in available.iter().chain(&installed_rows).chain(&updates) {
        assert!(!pkg.name.is_empty());
        let _ = pkg.display();
        let _ = pkg.index_line();
        let _ = pkg.record_line();
    }
    let _: HashMap<String, String> = installed;
});
