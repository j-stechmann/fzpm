// SPDX-License-Identifier: GPL-2.0-only

pub mod apt;
pub mod aur;
pub mod dnf;
pub mod flatpak;
pub mod pacman;

mod api;
mod config;
mod manager;
mod types;
mod util;

pub use api::Backend;
pub use config::{
    AptConfig, AurConfig, Config, DnfConfig, FlatpakConfig, GlobalConfig, PacmanConfig,
};
pub use manager::{
    Manager, RefreshMsg, RefreshResult, preview_for, resolve_install_details, synthetic_package,
};
pub use types::{Action, BackendError, CommandSpec, Plan, Preview, RefreshRequest};
pub(crate) use util::{
    command_failure, plan_label, require_names, run_text, run_text_env, stderr_is_benign,
    unique_names,
};
