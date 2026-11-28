// SPDX-License-Identifier: GPL-2.0-only

#![no_main]

use fzpm::model::BackendId;
use fzpm::util::{format_timestamp, pad, render_argv, sanitize_field, shell_quote, truncate};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = fzpm::util::parse_mode_name(&text);
    let cleaned = sanitize_field(&text);
    assert!(!cleaned.contains('\t'));
    assert!(!cleaned.contains('\n'));
    assert!(!cleaned.contains('\r'));
    assert!(!cleaned.contains('\u{1f}'));

    let truncated = truncate(&text, 10);
    assert!(truncated.chars().count() <= 10);

    let padded = pad(&text, 20);
    assert!(padded.chars().count() >= text.chars().count());

    let quoted = shell_quote(&text);
    assert!(!quoted.is_empty());

    let argv = vec![quoted, text.to_string()];
    let rendered = render_argv(&argv);
    assert!(!rendered.is_empty());

    let _ = format_timestamp(text.len() as i64);
    let _ = format_timestamp(-(text.len() as i64));
    let _ = BackendId::parse(&text).map(|id| {
        let _ = id.label();
        let _ = id.priority();
        let _ = id.as_str();
    });
});
