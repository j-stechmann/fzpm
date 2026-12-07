// SPDX-License-Identifier: GPL-2.0-only

use std::fmt;

use crate::error::AppError;
use crate::model::BackendId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    Update,
    Remove,
}

impl Action {
    pub fn verb(&self) -> &'static str {
        match self {
            Action::Install => "install",
            Action::Update => "update",
            Action::Remove => "remove",
        }
    }
}

/// A metadata refresh that must run before a backend can list fresh data.
///
/// Backends whose listing command already contacts the network (flatpak,
/// AUR helpers, pacman's `checkupdates`) return `None`. Backends that need
/// root to refresh use this so the flow can decide whether to ask for sudo.
#[derive(Clone, Debug)]
pub struct RefreshRequest {
    pub backend: BackendId,
    pub label: String,
    pub argv: Vec<String>,
    pub needs_root: bool,
}

impl RefreshRequest {
    /// A metadata refresh that must run as root.
    pub fn root(backend: BackendId, label: impl Into<String>, argv: Vec<String>) -> Self {
        Self {
            backend,
            label: label.into(),
            argv,
            needs_root: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub backend: BackendId,
    pub label: String,
    pub argv: Vec<String>,
    /// The command needs root privileges.
    pub sudo: bool,
    /// Credentials must be primed (true for AUR helpers that invoke sudo
    /// internally even though the helper itself runs as the user).
    pub needs_auth: bool,
    pub env: Vec<(String, String)>,
}

impl Plan {
    pub fn new(backend: BackendId, label: impl Into<String>, argv: Vec<String>) -> Self {
        Self {
            backend,
            label: label.into(),
            argv,
            sudo: false,
            needs_auth: false,
            env: Vec::new(),
        }
    }

    /// The plan itself must run as root and needs credentials primed.
    pub fn requiring_root(mut self) -> Self {
        self.sudo = true;
        self.needs_auth = true;
        self
    }

    /// The plan runs as the user but invokes sudo internally (AUR helpers).
    pub fn requiring_auth(mut self) -> Self {
        self.needs_auth = true;
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Whether running this plan may require sudo credentials.
    pub fn needs_credentials(&self) -> bool {
        self.sudo || self.needs_auth
    }
}

/// A backend failure with a user-facing message.
///
/// Backends keep producing the same messages as before; the type gives the
/// manager one place to decide whether the backend already named itself.
#[derive(Clone, Debug)]
pub struct BackendError {
    message: String,
}

impl BackendError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BackendError {}

impl From<String> for BackendError {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

impl From<&str> for BackendError {
    fn from(message: &str) -> Self {
        Self::new(message)
    }
}

impl From<BackendError> for AppError {
    fn from(err: BackendError) -> Self {
        AppError::new(err.message)
    }
}

/// A program invocation a backend wants the preview or detail path to run.
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    /// A resource the command needs alive while it runs, such as a shared lock
    /// on the database it reads. The preview path drops the spec only after the
    /// command has finished, so holding the guard here keeps that lock valid.
    pub(crate) _keepalive: Option<Box<dyn std::any::Any + Send>>,
}

impl CommandSpec {
    pub fn new(program: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            program: program.into(),
            args,
            _keepalive: None,
        }
    }

    /// A command that must keep `guard` alive until it has finished.
    pub(crate) fn guarded(
        program: impl Into<String>,
        args: Vec<String>,
        guard: impl std::any::Any + Send,
    ) -> Self {
        Self {
            program: program.into(),
            args,
            _keepalive: Some(Box::new(guard)),
        }
    }
}

/// What a backend wants the preview card to show.
pub enum Preview {
    /// Run the manager's own info command and print its output.
    Command(CommandSpec),
    /// Print backend-generated text (for example cached Flatpak refs).
    Text(String),
    /// The backend has no preview for this package.
    None,
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::CommandSpec;

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_guarded_command_owns_its_keepalive_until_dropped() {
        let dropped = Arc::new(AtomicBool::new(false));
        let spec = CommandSpec::guarded(
            "pacman",
            vec!["-Sii".to_string(), "foo".to_string()],
            DropFlag(dropped.clone()),
        );
        assert!(!dropped.load(Ordering::SeqCst));
        assert_eq!(spec.program, "pacman");
        assert_eq!(spec.args, ["-Sii", "foo"]);

        drop(spec);
        assert!(
            dropped.load(Ordering::SeqCst),
            "the scratch database lock must live as long as the command spec"
        );
    }
}
