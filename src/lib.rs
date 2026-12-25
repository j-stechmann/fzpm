// SPDX-License-Identifier: GPL-2.0-only

//! Library entry point.
//!
//! The command-line binary and the fuzzing/test targets share these modules.
//! Parsing code is kept here (rather than only in `main.rs`) so that fuzz
//! targets can exercise the exact code paths the binary uses.

#[macro_export]
macro_rules! outln {
    () => { $crate::util::safe_println(format_args!("")) };
    ($($arg:tt)*) => { $crate::util::safe_println(format_args!($($arg)*)) };
}

pub mod backend;
pub mod cache;
pub mod cancel;
pub mod cli;
pub mod error;
pub mod flow;
pub mod key;
pub mod model;
pub mod output;
pub mod picker;
pub mod preview;
pub mod stat;
pub mod sudo;
pub mod terminal;
pub(crate) mod updates;
pub mod util;
