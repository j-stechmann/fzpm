// SPDX-License-Identifier: GPL-2.0-only

use std::fmt;

/// Application error with an exit code and optional machine-readable kind.
#[derive(Debug, Clone)]
pub struct AppError {
    pub message: String,
    pub code: i32,
}

impl AppError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: 1,
        }
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: 2,
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for AppError {}

impl From<std::io::Error> for AppError {
    fn from(value: std::io::Error) -> Self {
        AppError::new(value.to_string())
    }
}

impl From<String> for AppError {
    fn from(value: String) -> Self {
        AppError::new(value)
    }
}

impl From<&str> for AppError {
    fn from(value: &str) -> Self {
        AppError::new(value)
    }
}

pub type Result<T> = std::result::Result<T, AppError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_and_conversions() {
        let plain = AppError::new("plain failure");
        assert_eq!(plain.to_string(), "plain failure");
        assert_eq!(plain.code, 1);

        let usage = AppError::usage("bad arguments");
        assert_eq!(usage.to_string(), "bad arguments");
        assert_eq!(usage.code, 2);

        let from_string: AppError = String::from("from string").into();
        assert_eq!(from_string.message, "from string");
        let from_str: AppError = "from str".into();
        assert_eq!(from_str.message, "from str");

        let io: AppError = std::io::Error::new(std::io::ErrorKind::NotFound, "missing").into();
        assert!(io.message.contains("missing"));

        fn assert_error<E: std::error::Error>(_: &E) {}
        assert_error(&plain);
    }
}
