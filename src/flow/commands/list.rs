// SPDX-License-Identifier: GPL-2.0-only

use crate::cache;
use crate::cache::Mode;
use crate::error::Result;
use crate::flow::{App, warn_unavailable_backends};
use crate::model::Package;

use super::{
    coherent_packages, ensure_cache, ensure_empty_view_is_current, print_packages, warn_stale_view,
};

pub fn list(app: &App, mode: Mode, refresh: bool, limit: Option<usize>) -> Result<i32> {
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
    let mut packages: Vec<Package> = coherent_packages(app, mode)?
        .into_iter()
        .filter(|pkg| app.manager.allows(&pkg.backend))
        .collect();
    packages.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.backend.cmp(&b.backend))
            .then_with(|| a.repo.cmp(&b.repo))
            .then_with(|| a.version.cmp(&b.version))
    });
    if let Some(limit) = limit {
        packages.truncate(limit);
    }
    print_packages(app, &packages, "package", "packages")?;
    Ok(0)
}
