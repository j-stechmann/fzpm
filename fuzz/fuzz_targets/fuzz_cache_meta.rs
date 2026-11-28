// SPDX-License-Identifier: GPL-2.0-only

#![no_main]

use fzpm::model::BackendStat;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // The cache meta file is untrusted input from a previous version or a
    // crashed writer; deserialization must never panic.
    if let Ok(meta) = serde_json::from_slice::<fzpm::cache::CacheMeta>(data) {
        let _ = meta.version;
        let _ = meta.mode.len();
        let _ = meta.count;
        let _ = meta.generation.len();
        for stat in &meta.backends {
            let _ = stat.backend.len();
            let _ = stat.count;
            let _ = stat.duration_ms;
            let _ = stat.error.as_ref().map(String::len);
            let _ = stat.note.as_ref().map(String::len);
        }
        let encoded = serde_json::to_vec(&meta).expect("serialize meta");
        let _ = serde_json::from_slice::<fzpm::cache::CacheMeta>(&encoded);
    }
    if let Ok(stats) = serde_json::from_slice::<Vec<BackendStat>>(data) {
        let _ = stats.len();
    }
});
