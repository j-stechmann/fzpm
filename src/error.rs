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
