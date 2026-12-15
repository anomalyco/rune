//! Typed failure outcomes for lazy WebAssembly code-splitting boundaries.

use std::fmt;

/// Error returned when loading or verifying a `#[rune::split]` chunk fails.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SplitError {
    /// Fetching the split chunk failed with an HTTP status code, or `0` for a transport error.
    Fetch(u16),
    /// The fetched WebAssembly chunk failed to compile or instantiate.
    Compile,
    /// The loaded chunk's build identifier did not match the running main module.
    Stale {
        expected: Box<str>,
        found: Box<str>,
    },
    /// Loading the split chunk exceeded the configured deadline.
    Timeout,
}

impl SplitError {
    /// Constructs [`SplitError::Stale`] from any string-like build identifiers.
    pub fn stale(expected: impl Into<Box<str>>, found: impl Into<Box<str>>) -> Self {
        Self::Stale {
            expected: expected.into(),
            found: found.into(),
        }
    }

    /// Returns `true` when the failure is transient and retrying the chunk load may succeed.
    pub const fn is_retryable(&self) -> bool {
        matches!(self, Self::Fetch(_) | Self::Compile | Self::Timeout)
    }
}

impl fmt::Display for SplitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fetch(0) => f.write_str("failed to fetch split chunk (network error)"),
            Self::Fetch(status) => write!(f, "failed to fetch split chunk (HTTP {status})"),
            Self::Compile => f.write_str("failed to compile or instantiate split chunk"),
            Self::Stale { expected, found } => write!(
                f,
                "stale split chunk (expected build `{expected}`, found `{found}`)"
            ),
            Self::Timeout => f.write_str("split chunk load timed out"),
        }
    }
}

impl std::error::Error for SplitError {}