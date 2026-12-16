//! Lean compile-time stub for `crate::print` when `desktop-shell` is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PrintOutcome {
    Submitted,
    Cancelled,
    Unsupported,
}

impl PrintOutcome {
    #[inline(always)]
    pub const fn is_submitted(self) -> bool {
        matches!(self, Self::Submitted)
    }

    #[inline(always)]
    pub const fn is_cancelled(self) -> bool {
        matches!(self, Self::Cancelled)
    }

    #[inline(always)]
    pub const fn is_unsupported(self) -> bool {
        matches!(self, Self::Unsupported)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrintError {
    Invalid(String),
    Unsupported,
    Failed(String),
}

impl fmt::Display for PrintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(why) => write!(f, "invalid print input: {why}"),
            Self::Unsupported => f.write_str("printing is unsupported for this source or platform"),
            Self::Failed(why) => write!(f, "print failed: {why}"),
        }
    }
}

impl std::error::Error for PrintError {}

pub type PrintResult = Result<PrintOutcome, PrintError>;

#[derive(Clone, Debug, Default)]
pub struct PrintJob;

impl PrintJob {
    #[inline(always)]
    pub fn pdf(_pdf_bytes: Vec<u8>) -> Self {
        Self
    }

    #[inline(always)]
    pub fn print(&self) -> PrintResult {
        Ok(PrintOutcome::Unsupported)
    }
}

#[inline(always)]
pub fn print_supported() -> bool {
    false
}
