//! Embedded Rust syntax-contract guard for live hot patching.
//!
//! Non-const, inert-attributed free function bodies (excluding `main`), inherent `impl` method
//! bodies, and value-only edits to `const` items (primitives, `&str`, fixed arrays, slices,
//! tuples, and literal values in pure value constructors) may change without a restart when the
//! constant is not pinned by a type, array length, const generic, enum discriminant, `const fn`,
//! `static`, startup code, or non-safe macro. Any change to types, statics, layout-determining
//! constants, const fn bodies, function signatures, trait impls, imports, unknown attributes, or
//! non-safe macros triggers a rebuild and restart.

mod analyze;
mod expr;
mod lex;
mod parse;

use std::fmt;

/// Error returned when a Rust source file fails lexical or structural parsing during guard checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardError {
    message: String,
    is_depth_limit: bool,
}

impl GuardError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_depth_limit: false,
        }
    }

    pub(crate) fn depth_limit(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_depth_limit: true,
        }
    }

    /// Returns `true` when parsing stopped at the guard's nesting limit rather than on a syntax
    /// error. Callers should fall back conservatively (restart) instead of reporting a syntax error.
    pub fn is_depth_limit(&self) -> bool {
        self.is_depth_limit
    }
}

impl fmt::Display for GuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GuardError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardOutcome {
    Compatible,
    RestartNeeded,
    SyntaxError(String),
}

/// Computes the persistent layout/ABI contract fingerprint of a single Rust source file.
pub fn contract(src: &str) -> Result<String, GuardError> {
    analyze::contract_with_pinned(src, None)
}

/// Compares a source file before and after an edit in single-file mode (without sibling crate
/// files) to decide whether live patching is safe.
pub fn check_edit(before: &str, after: &str) -> GuardOutcome {
    check_edit_with_pinned(before, after, None)
}

/// Compares a source file before and after an edit while checking sibling crate `.rs` files for
/// cross-file layout, static, const-fn, discriminant, or macro references to edited constants.
pub fn check_edit_in_crate<'a>(
    before: &str,
    after: &str,
    other_sources: impl IntoIterator<Item = &'a str>,
) -> GuardOutcome {
    let crate_pinned = analyze::collect_crate_pinned(other_sources);
    check_edit_with_pinned(before, after, crate_pinned.as_ref())
}

fn check_edit_with_pinned(
    before: &str,
    after: &str,
    crate_pinned: Option<&std::collections::HashSet<String>>,
) -> GuardOutcome {
    match (
        analyze::contract_with_pinned(before, crate_pinned),
        analyze::contract_with_pinned(after, crate_pinned),
    ) {
        (Ok(a), Ok(b)) if a == b => GuardOutcome::Compatible,
        (Ok(_), Ok(_)) => GuardOutcome::RestartNeeded,
        (_, Err(e)) if !e.is_depth_limit() => GuardOutcome::SyntaxError(e.to_string()),
        (Err(e), _) if !e.is_depth_limit() => GuardOutcome::SyntaxError(e.to_string()),
        (_, Err(_)) | (Err(_), _) => GuardOutcome::RestartNeeded,
    }
}

#[cfg(test)]
#[path = "guard/regression_tests.rs"]
mod regression_tests;

#[cfg(test)]
#[path = "guard_tests.rs"]
mod tests;