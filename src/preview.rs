// SPDX-License-Identifier: GPL-2.0-only

use std::process::Output;

use crate::backend::{Action, Config, Manager, Plan};
use crate::cache;
use crate::model::{BackendId, Package};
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
    let pkg = mode
        .and_then(|mode| cache::lookup_in_mode(mode, key))
        .or_else(|| cache::lookup(key));
    let Some(pkg) = pkg else {
        crate::outln!("Package details are not available yet.");
        crate::outln!("Key: {key}");
        return Ok(());
    };
    // This command is also a direct diagnostic path. The picker never offers
    // keys from unavailable backends, so only an explicit filter hides a
    // built-in backend here; a missing helper can still print its own
    // explanation. Custom records have no backend filter or manager stanza.
    if pkg.backend.is_builtin() && !cfg.allows(&pkg.backend) {
        crate::outln!(
            "Package details are hidden because the {} backend is not enabled for this invocation.",
            pkg.backend.label()
        );
        return Ok(());
    }
    show_stanza(cfg, &pkg, mode == Some(cache::Mode::Installed));
    Ok(())
}

/// Ask the manager for this package's own info stanza and print it as-is.
///
/// Like omarchy, install/update previews use the sync stanza (`-Sii`) while
/// the remove picker shows what is installed (`-Qi`).
fn show_stanza(cfg: &Config, pkg: &Package, installed: bool) {
    if pkg.backend == BackendId::Flatpak
        && (installed || matches!(pkg.status, crate::model::Status::Upgrade { .. }))
    {
        print_installed_flatpak(pkg);
        return;
    }
    let scratch = if pkg.backend == BackendId::Pacman && !installed {
        crate::backend::pacman::fresh_sync_db(&cfg.checkupdates_cmd)
    } else {
        None
    };
    let name = pkg.name.clone();
    let (program, args) = match pkg.backend {
        BackendId::Pacman => {
            let mut args = vec![if installed { "-Qi" } else { "-Sii" }.to_string()];
            if let Some(dbpath) = &scratch {
                args.push("--dbpath".into());
                args.push(dbpath.path().display().to_string());
            }
            args.push(name);
            (cfg.pacman_cmd.clone(), args)
        }
        BackendId::Aur => match &cfg.aur_helper {
            Some(helper) => (
                helper.clone(),
                vec![if installed { "-Qi" } else { "-Siia" }.to_string(), name],
            ),
            None => {
                crate::outln!("No AUR helper is available.");
                crate::outln!("AUR URL : https://aur.archlinux.org/packages/{name}");
                return;
            }
        },
        BackendId::Flatpak => (cfg.flatpak_cmd.clone(), vec!["search".to_string(), name]),
        BackendId::Apt => (cfg.apt_list.clone(), vec!["show".to_string(), name]),
        BackendId::Dnf => (cfg.dnf_cmd.clone(), vec!["info".to_string(), name]),
        BackendId::Custom(_) => {
            crate::outln!("No preview is available for {}.", pkg.name);
            return;
        }
    };
    match run_capture(&program, &args) {
        Ok(output) => print_output(&program, &args, &output),
        Err(err) => crate::outln!("{err}"),
    }
}

fn print_installed_flatpak(pkg: &Package) {
    let branch = pkg
        .extra
        .iter()
        .find(|(key, _)| key == "Branch")
        .map(|(_, value)| value.as_str())
        .unwrap_or("");
    let installation = if pkg.scope.is_empty() {
        "system"
    } else {
        &pkg.scope
    };
    if let Some((name, _)) = pkg.description.split_once(" · ")
        && !name.is_empty()
        && name != pkg.name
    {
        crate::outln!("Name            : {name}");
    }
    crate::outln!("Application ID  : {}", pkg.name);
    if matches!(pkg.status, crate::model::Status::Upgrade { .. }) {
        if let Some(installed) = &pkg.installed_version {
            crate::outln!("Installed Version : {installed}");
        }
        crate::outln!("Available Version : {}", pkg.version);
    } else {
        crate::outln!("Version         : {}", pkg.version);
    }
    crate::outln!("Origin          : {}", pkg.repo);
    crate::outln!("Installation    : {installation}");
    if !branch.is_empty() {
        crate::outln!("Branch          : {branch}");
        crate::outln!("Ref             : {}/{}/{}", pkg.name, pkg.arch, branch);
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
/// Only commands from enabled and detected backends are shown, using the same
/// planner and final argv the action will execute. Rendering this on demand
/// keeps the picker startup path free of package-manager queries.
fn print_all_card(manager: &Manager) {
    crate::util::safe_print(&all_card_text(manager));
}

fn all_card_text(manager: &Manager) -> String {
    use std::fmt::Write as _;

    let mut text = String::new();
    let _ = writeln!(text, "ALL — update everything");
    let _ = writeln!(text);
    let _ = writeln!(
        text,
        "Covers each enabled and available backend's full upgrade."
    );
    let _ = writeln!(text);
    let packages = cache::cached_updates();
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
    } else {
        if manager.has(&BackendId::Aur) {
            if manager.has(&BackendId::Pacman) {
                let _ = writeln!(
                    text,
                    "The AUR helper upgrades repositories and AUR packages; pacman is not listed separately."
                );
            } else {
                let _ = writeln!(
                    text,
                    "The AUR helper upgrades repository packages as well as AUR packages."
                );
            }
        }
        let _ = writeln!(
            text,
            "The following non-interactive commands make up the full upgrade:"
        );
        let _ = writeln!(text);
        for plan in &plans {
            let command = render_argv(&sudo::final_argv(&manager.config, plan));
            let _ = writeln!(text, "  {command}");
        }
        if plans.iter().any(Plan::needs_credentials) && sudo::required(&manager.config) {
            let _ = writeln!(text);
            let _ = writeln!(
                text,
                "A real run asks for administrator credentials once when needed."
            );
        }
        let _ = writeln!(text);
        let _ = writeln!(
            text,
            "The package list refreshes in the background when refresh is enabled."
        );
    }
    text
}
