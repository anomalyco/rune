//! [`ScriptError`] and [`JsError`]: structured errors reported instead of panicking.

use std::fmt::{self, Write as _};

use psychoscript::{Diagnostic, DiagnosticKind};

#[cfg(feature = "runtime")]
use crate::bridge::{HostCtx, Val};

/// What went wrong when compiling or running a script.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The source doesn't parse or uses unsupported syntax. A reload keeps the running VM.
    Syntax,
    /// The script threw an error, or called something with invalid arguments.
    Runtime,
    /// One entry into the VM exceeded its CPU-time slice budget.
    Timeout,
    /// The VM reached its heap memory limit.
    Memory,
    /// The script has no entry module, or the entry module has no such export.
    Missing,
}

/// A script error with kind and diagnostic message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptError {
    pub kind: ErrorKind,
    pub message: String,
}

impl ScriptError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        ScriptError {
            kind,
            message: message.into(),
        }
    }

    /// The first line of the message.
    pub fn summary(&self) -> &str {
        self.message.lines().next().unwrap_or_default()
    }
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ScriptError {}

impl From<Diagnostic> for ScriptError {
    fn from(diag: Diagnostic) -> Self {
        let kind = match diag.kind {
            DiagnosticKind::ParseError | DiagnosticKind::UnsupportedSyntax => ErrorKind::Syntax,
            DiagnosticKind::TimeoutExceeded | DiagnosticKind::SliceExceeded => ErrorKind::Timeout,
            DiagnosticKind::MemoryLimitExceeded => ErrorKind::Memory,
            _ => ErrorKind::Runtime,
        };
        let mut message = diag.message_lossy();
        if let Some((line, col)) = diag.location
            && !message.contains(&format!(":{line}:{col}"))
        {
            write!(message, " ({line}:{col})").ok();
        }
        ScriptError { kind, message }
    }
}

/// An error returned from host bindings or JS helpers.
#[cfg(feature = "runtime")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsError {
    pub kind: ErrorKind,
    pub message: String,
}

/// Result alias for host bindings and JS helpers.
#[cfg(feature = "runtime")]
pub type JsResult<T> = Result<T, JsError>;

#[cfg(feature = "runtime")]
impl JsError {
    pub fn runtime(message: impl Into<String>) -> Self {
        JsError {
            kind: ErrorKind::Runtime,
            message: message.into(),
        }
    }

    pub fn type_error(message: impl Into<String>) -> Self {
        let message: String = message.into();
        JsError {
            kind: ErrorKind::Runtime,
            message: ["TypeError: ", message.as_str()].concat(),
        }
    }

    pub fn syntax(message: impl Into<String>) -> Self {
        JsError {
            kind: ErrorKind::Syntax,
            message: message.into(),
        }
    }

    pub fn missing(message: impl Into<String>) -> Self {
        JsError {
            kind: ErrorKind::Missing,
            message: message.into(),
        }
    }

    /// Converts this error into a throwable JS `Error` or `TypeError` value.
    pub fn to_val(&self, ctx: &mut HostCtx<'_>) -> Val {
        if let Some(msg) = self.message.strip_prefix("TypeError: ") {
            ctx.type_error(msg)
        } else {
            ctx.error(&self.message)
        }
    }
}

#[cfg(feature = "runtime")]
impl fmt::Display for JsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

#[cfg(feature = "runtime")]
impl std::error::Error for JsError {}

#[cfg(feature = "runtime")]
impl From<Diagnostic> for JsError {
    fn from(diag: Diagnostic) -> Self {
        let e = ScriptError::from(diag);
        JsError {
            kind: e.kind,
            message: e.message,
        }
    }
}

#[cfg(feature = "runtime")]
impl From<ScriptError> for JsError {
    fn from(e: ScriptError) -> Self {
        JsError {
            kind: e.kind,
            message: e.message,
        }
    }
}

#[cfg(feature = "runtime")]
impl From<JsError> for ScriptError {
    fn from(e: JsError) -> Self {
        ScriptError {
            kind: e.kind,
            message: e.message,
        }
    }
}

#[cfg(feature = "serde")]
impl From<serde_json::Error> for JsError {
    fn from(e: serde_json::Error) -> Self {
        JsError::runtime(e.to_string())
    }
}
