// SPDX-License-Identifier: GPL-2.0-only

use std::process::Output;

use crate::backend::{Config, Manager};
use crate::cache;
use crate::model::{BackendId, Package};
use crate::util::run_capture;

/// Render the fzf preview for `key` to stdout.
///
/// The preview is the package manager's own stanza (`pacman -Sii`,
/// `yay -Siia`, `flatpak search`, `apt show`, `dnf info`) printed verbatim, the
/// same way the omarchy package pickers do it. The manager decides what to
/// show and colors are left to fzf and the terminal theme.
pub fn render(cfg: &Config, key: &str) -> Result<(), String> {
    if key == "__all__" {
        print_all_card(cfg);
        return Ok(());
    }
    let mode = std::env::var("FZPM_PICKER_MODE")
        .ok()
        .and_then(|value| crate::util::parse_mode_name(&value));
    let pkg = mode
        .and_then(|mode| cache::lookup_in_mode(mode, key))
        .or_else(|| cache::lookup(key));
    let Some(pkg) = pkg else {
        crate::outln!("Package details are not available yet.");
        crate::outln!("Key: {key}");
        return Ok(());
    };
    show_stanza(cfg, &pkg, mode == Some(cache::Mode::Installed));
    Ok(())
}

/// Ask the manager for this package's own info stanza and print it as-is.
///
/// Like omarchy, install/update previews use the sync stanza (`-Sii`) while
/// the remove picker shows what is installed (`-Qi`).
fn show_stanza(cfg: &Config, pkg: &Package, installed: bool) {
    let name = pkg.name.clone();
    let (program, args) = match pkg.backend {
        BackendId::Pacman => {
            let mut args = vec![if installed { "-Qi" } else { "-Sii" }.to_string()];
            if !installed && let Some(dbpath) = crate::backend::pacman::fresh_sync_db() {
                args.push("--dbpath".into());
                args.push(dbpath.display().to_string());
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

fn print_output(program: &str, args: &[String], output: &Output) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut printed = false;
    if !stdout.trim().is_empty() {
        crate::util::safe_print(&stdout);
        if !stdout.ends_with('\n') {
            crate::outln!();
        }
        printed = true;
    }
    if !output.status.success() {
        if !stderr.trim().is_empty() {
            crate::util::safe_print(&stderr);
            if !stderr.ends_with('\n') {
                crate::outln!();
            }
        } else if !printed {
            crate::outln!("{} {} failed ({}).", program, args.join(" "), output.status);
        }
    }
}

fn print_all_card(cfg: &Config) {
    crate::outln!("ALL — update everything");
    crate::outln!();
    crate::outln!("Selects every package that currently has an update available.");
    crate::outln!();
    let manager = Manager::detect(cfg.clone());
    // Keep this in step with `Manager::plans(Action::Update, _, all)`: an
    // available AUR helper performs the combined repository + AUR sysupgrade,
    // so pacman is deliberately not run a second time in that case.
    let aur_available = manager.has(&BackendId::Aur);
    let mut commands: Vec<(String, String)> = Vec::new();
    for id in manager.ids() {
        if id == BackendId::Pacman && aur_available {
            continue;
        }
        match id {
            BackendId::Pacman => {
                commands.push((cfg.pacman_cmd.clone(), "-Syu --noconfirm".to_string()))
            }
            BackendId::Aur => commands.push((
                cfg.aur_helper_name()
                    .unwrap_or_else(|| "aur helper".to_string()),
                "-Syu --sudoloop --noconfirm   (repos + AUR)".to_string(),
            )),
            BackendId::Flatpak => commands.push((
                cfg.flatpak_cmd.clone(),
                "update -y --noninteractive".to_string(),
            )),
            BackendId::Apt => {
                let apt = cfg.apt_get.clone();
                commands.push((apt.clone(), format!("update && {apt} upgrade -y")));
            }
            BackendId::Dnf => {
                commands.push((cfg.dnf_cmd.clone(), "-y --refresh upgrade".to_string()))
            }
            BackendId::Custom(name) => commands.push((name, "(custom backend)".to_string())),
        }
    }
    if commands.is_empty() {
        crate::outln!("No supported package manager backend was detected.");
    } else {
        if aur_available && manager.has(&BackendId::Pacman) {
            crate::outln!(
                "The AUR helper upgrades repositories and AUR packages without further prompts:"
            );
        } else {
            crate::outln!("Each detected backend is asked to upgrade without further prompts:");
        }
        crate::outln!();
        let width = commands
            .iter()
            .map(|(program, _)| program.len())
            .max()
            .unwrap_or(0);
        for (program, args) in commands {
            crate::outln!("  {program:<width$} {args}", width = width);
        }
    }
    crate::outln!();
    crate::outln!("The package list is updated live while caches refresh.");
}
