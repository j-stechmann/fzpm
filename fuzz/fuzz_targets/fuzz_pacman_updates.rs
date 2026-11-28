// SPDX-License-Identifier: GPL-2.0-only

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let updates = fzpm::backend::pacman::parse_updates(&text);
    // Every accepted row must have the three fields the caller relies on.
    for update in updates {
        assert!(!update.name.is_empty());
        assert!(!update.from.is_empty());
        assert!(!update.to.is_empty());
    }
});
