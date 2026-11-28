// SPDX-License-Identifier: GPL-2.0-only

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // Covers gzip, zstd and plain tar detection as well as tar traversal.
    // `max_len` is kept small by the runner to avoid decompression bombs.
    let _ = fzpm::backend::pacman::parse_db_bytes(data);
});
