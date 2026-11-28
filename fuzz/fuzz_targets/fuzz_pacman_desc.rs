// SPDX-License-Identifier: GPL-2.0-only

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let entry = fzpm::backend::pacman::parse_desc(&text);
    // Access every field so malformed sections cannot leave hidden panics in
    // the lazy getters. Multiple values are legal for pacman's list fields.
    let _ = entry.get_one("NAME");
    let _ = entry.get_all("DEPENDS");
    let _ = entry.get_u64("CSIZE");
    let _ = entry.get_i64("BUILDDATE");
});
