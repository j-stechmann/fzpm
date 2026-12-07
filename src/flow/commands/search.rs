// SPDX-License-Identifier: GPL-2.0-only

use crate::cache;
use crate::cache::Mode;
use crate::error::Result;
use crate::flow::{App, warn_unavailable_backends};
use crate::model::Package;

use super::{
    coherent_packages, ensure_cache, ensure_empty_view_is_current, print_packages, warn_stale_view,
};

pub fn search(
    app: &App,
    query: &str,
    mode: Mode,
    refresh: bool,
    limit: Option<usize>,
) -> Result<i32> {
    let _root_lock = match cache::RootLock::acquire(false) {
        Ok(lock) => Some(lock),
        Err(err) => {
            app.out.warn(format!(
                "could not acquire the fzpm cache lock ({err}); reading without it"
            ));
            None
        }
    };
    warn_unavailable_backends(app);
    ensure_cache(app, mode, refresh)?;
    ensure_empty_view_is_current(app, mode)?;
    warn_stale_view(app, mode);
    // Matching is intentionally name-only: descriptions and repositories are
    // display data, not search keys. This mirrors the interactive picker.
    let needle = query.to_lowercase();
    let mut matches: Vec<(Package, String)> = coherent_packages(app, mode)?
        .into_iter()
        .filter(|pkg| app.manager.allows(&pkg.backend))
        .filter_map(|pkg| {
            let name = pkg.name.to_lowercase();
            name.contains(&needle).then_some((pkg, name))
        })
        .collect();
    matches.sort_by(|(a, a_name), (b, b_name)| {
        let a_exact = a_name == &needle;
        let b_exact = b_name == &needle;
        let a_prefix = a_name.starts_with(&needle);
        let b_prefix = b_name.starts_with(&needle);
        b_exact
            .cmp(&a_exact)
            .then_with(|| b_prefix.cmp(&a_prefix))
            .then_with(|| a_name.cmp(b_name))
            .then_with(|| a.backend.cmp(&b.backend))
            .then_with(|| a.repo.cmp(&b.repo))
            .then_with(|| a.version.cmp(&b.version))
    });
    let mut packages: Vec<Package> = matches.into_iter().map(|(pkg, _)| pkg).collect();
    let matched = packages.len();
    if let Some(limit) = limit {
        packages.truncate(limit);
    }
    print_packages(app, &packages, "result", "results")?;
    Ok(if matched == 0 { 1 } else { 0 })
}
