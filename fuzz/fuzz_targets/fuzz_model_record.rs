// SPDX-License-Identifier: GPL-2.0-only

#![no_main]

use fzpm::model::{Package, Status};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let line = String::from_utf8_lossy(data);
    if let Some(pkg) = Package::from_record(&line) {
        // A parsed record must serialize back to the same 19 tab-separated
        // columns; this is the invariant the cache depends on.
        let record = pkg.record_line();
        assert_eq!(record.split('\t').count(), 19, "{record:?}");
        let again = Package::from_record(&record).expect("record roundtrip");
        assert_eq!(again.key, pkg.key);
        assert_eq!(again.status, pkg.status);
        let _ = again.display();
        let _ = again.source_label();
        let _ = again.index_line();
        let summary = again.summary_line();
        assert_eq!(summary.lines().count(), 1, "{summary:?}");
        assert!(!summary.chars().any(char::is_control), "{summary:?}");
        assert!(!again.is_all_marker() || again.key == "__all__");
    }

    if let Some(status) = Status::parse(&line) {
        let encoded = status.code();
        let decoded = Status::parse(&encoded).expect("status roundtrip");
        assert_eq!(decoded, status);
    }
});
