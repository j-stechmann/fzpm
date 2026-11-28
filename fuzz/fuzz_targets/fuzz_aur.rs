// SPDX-License-Identifier: GPL-2.0-only

#![no_main]

use std::collections::HashMap;

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let installed: HashMap<String, String> = HashMap::new();
    let listed = fzpm::backend::aur::parse_list_output(&text, false, &installed);
    let names_only = fzpm::backend::aur::parse_list_output(&text, true, &installed);
    let updates = fzpm::backend::aur::parse_updates_output(&text, &installed);
    for pkg in listed.iter().chain(&names_only).chain(&updates) {
        assert!(!pkg.name.is_empty());
        assert_eq!(pkg.backend, fzpm::model::BackendId::Aur);
        let _ = pkg.record_line();
    }
});
