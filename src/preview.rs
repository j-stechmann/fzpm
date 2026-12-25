// SPDX-License-Identifier: GPL-2.0-only

use std::process::Output;

use crate::backend::{Action, Config, Manager, Preview};
use crate::cache;
use crate::model::Package;
use crate::sudo;
use crate::util::{render_argv, run_capture};

/// Render the fzf preview for `key` to stdout.
///
/// Most previews are the package manager's own stanza (`pacman -Sii`,
/// `yay -Siia`, `flatpak search`, `apt show`, `dnf info`) printed verbatim.
/// Flatpak rows in the installed picker and update view are synthesized from
/// cached ref fields, and the synthetic `ALL` entry is a generated plan card.
pub fn render(cfg: &Config, key: &str) -> Result<(), String> {
    if key == "__all__" {
        // Build the card lazily in the preview process. Keeping this out of
        // the picker startup path means a slow package manager cannot delay
        // fzf opening, and the card is always derived from the same live
        // manager detection the action uses.
        print_all_card(&Manager::detect(cfg.clone()));
        return Ok(());
    }
    let mode = std::env::var("FZPM_PICKER_MODE")
        .ok()
        .and_then(|value| crate::cache::Mode::from_name(&value));
    let mut pkg = None;
    if let Some(mode) = mode {
        pkg = cache::lookup_in_mode(mode, key).map_err(|err| err.message)?;
    }
    if pkg.is_none() {
        pkg = cache::lookup(key).map_err(|err| err.message)?;
    }
    let Some(pkg) = pkg else {
        crate::outln!("Package details are not available yet.");
        crate::outln!("Key: {key}");
        return Ok(());
    };
    // This command is also a direct diagnostic path. The picker never offers
    // keys from unavailable backends, so only an explicit filter hides a
    // backend here; a missing helper can still print its own explanation.
    if !cfg.allows(&pkg.backend) {
        crate::outln!(
            "Package details are hidden because the {} backend is not enabled for this invocation.",
            pkg.backend.label()
        );
        return Ok(());
    }
    show_stanza(cfg, &pkg, mode == Some(cache::Mode::Installed));
    Ok(())
}

/// Ask the owning backend for this package's info card.
///
/// Like omarchy, install/update previews use the sync stanza (`-Sii`) while
/// the remove picker shows what is installed (`-Qi`).
fn show_stanza(cfg: &Config, pkg: &Package, installed: bool) {
    match crate::backend::preview_for(cfg, pkg, installed) {
        Preview::Text(text) => crate::util::safe_print(&text),
        Preview::Command(spec) => match run_capture(&spec.program, &spec.args) {
            Ok(output) => print_output(&spec.program, &spec.args, &output),
            Err(err) => crate::outln!("{err}"),
        },
        Preview::None => crate::outln!("No preview is available for {}.", pkg.name),
    }
}

fn print_output(program: &str, args: &[String], output: &Output) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stdout.trim().is_empty() {
        crate::util::safe_print(&stdout);
        if !stdout.ends_with('\n') {
            crate::outln!();
        }
    }
    if !output.status.success() {
        if !stderr.trim().is_empty() {
            crate::util::safe_print(&stderr);
            if !stderr.ends_with('\n') {
                crate::outln!();
            }
        } else {
            crate::outln!("{} {} failed ({}).", program, args.join(" "), output.status);
        }
    }
}

/// Build the `ALL` preview card from the manager's full-upgrade plans.
///
/// Only packages and commands from enabled and detected backends are shown,
/// using the same planner and final argv the action will execute. Rendering
/// this on demand keeps the picker startup path free of package-manager
/// queries.
fn print_all_card(manager: &Manager) {
    crate::util::safe_print(&all_card_text(manager));
}

fn all_card_text(manager: &Manager) -> String {
    use std::fmt::Write as _;

    let mut text = String::new();
    let _ = writeln!(text, "ALL — update everything");
    let _ = writeln!(text);
    let packages = match cache::load_update_snapshot() {
        Ok(Some(snapshot)) => {
            let fresh: std::collections::HashSet<String> =
                crate::stat::CacheHealth::from_snapshot(&snapshot)
                    .fresh_set()
                    .into_iter()
                    .map(str::to_string)
                    .collect();
            if snapshot.generation_stale || snapshot.generation != cache::generation() {
                Vec::new()
            } else {
                snapshot
                    .packages
                    .into_iter()
                    .filter(|pkg| {
                        !pkg.is_all_marker()
                            && manager.allows(&pkg.backend)
                            && fresh.contains(pkg.backend.as_str())
                    })
                    .collect()
            }
        }
        Ok(None) => Vec::new(),
        Err(err) => {
            let _ = writeln!(text, "Could not read the update cache: {err}");
            return text;
        }
    };
    let plans = match manager.plans(Action::Update, &packages, true, false) {
        Ok(plans) => plans,
        Err(err) => {
            let _ = writeln!(text, "Could not build the upgrade plan: {err}");
            return text;
        }
    };
    if manager.ids().is_empty() {
        let _ = writeln!(
            text,
            "No supported package manager backend is enabled and available."
        );
    } else if plans.is_empty() {
        let _ = writeln!(
            text,
            "No upgrade commands are needed for the enabled backends."
        );
        if !packages.is_empty() {
            let _ = writeln!(text);
        }
    } else {
        let _ = writeln!(text, "Commands to run:");
        for plan in &plans {
            let command = render_argv(&sudo::final_argv(&manager.config, plan));
            let _ = writeln!(text, "  {command}");
        }
        let _ = writeln!(text);
    }
    if !packages.is_empty() {
        let _ = writeln!(text, "Packages to update ({}):", packages.len());
        for pkg in &packages {
            let _ = writeln!(text, "{}", pkg.summary_line());
        }
    } else if !plans.is_empty() {
        let _ = writeln!(text, "No cached package updates.");
    }
    text
}
