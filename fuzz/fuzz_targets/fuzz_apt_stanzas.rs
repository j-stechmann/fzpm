// SPDX-License-Identifier: GPL-2.0-only

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let stanzas = fzpm::backend::apt::parse_stanzas(&text);
    for stanza in &stanzas {
        // Parsing must never invent a key without a value entry.
        for (key, value) in stanza {
            assert!(!key.is_empty(), "{key:?} => {value:?}");
        }
    }
    // Idempotence is not expected (continuation folding is contextual), but a
    // second pass over the original text must be deterministic.
    let again = fzpm::backend::apt::parse_stanzas(&text);
    assert_eq!(stanzas, again);
});
