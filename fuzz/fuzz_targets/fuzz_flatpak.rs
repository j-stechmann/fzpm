// SPDX-License-Identifier: GPL-2.0-only

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let installed = fzpm::backend::flatpak::parse_installed_apps(&text);
    let refs = fzpm::backend::flatpak::parse_available_refs(&text);
    let _ = fzpm::backend::flatpak::parse_installed_apps_json(&text);
    let _ = fzpm::backend::flatpak::parse_available_refs_json(&text);
    let scopes = fzpm::backend::flatpak::installation_scopes_from_json(&text);
    if let Ok(Some(scopes)) = scopes {
        for scope in &scopes {
            assert!(!scope.is_empty());
        }
    }
    for app in &installed {
        assert!(!app.application.is_empty());
        assert!(!app.installation.is_empty());
    }
    for reference in &refs {
        assert!(!reference.application.is_empty());
        let _ = reference.branch.len();
    }
});
