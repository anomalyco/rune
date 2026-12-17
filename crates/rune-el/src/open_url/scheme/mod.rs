use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
pub mod token;
pub use token::UrlSchemeRestoreToken;

/// Why a URL scheme query, claim, registration, or restore operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UrlSchemeError {
    /// Not a valid URL scheme (must be an ASCII letter followed by ASCII letters, digits, `+`,
    /// `-`, or `.`, without `:` or `//`, up to 256 bytes) or a malformed restore token.
    Invalid,
    /// This platform or build cannot perform the requested URL scheme operation (for example web,
    /// iOS, Android, a macOS build not running from an `.app` bundle, macOS before 12, or Linux
    /// without XDG/HOME directories).
    Unsupported(String),
    /// The system refused or failed, the restore token did not match, or the app ended before the
    /// request ran.
    Failed(String),
}

impl fmt::Display for UrlSchemeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("not a URL scheme"),
            Self::Unsupported(why) => write!(f, "can't handle a URL scheme here: {why}"),
            Self::Failed(why) => write!(f, "URL scheme operation failed: {why}"),
        }
    }
}

impl std::error::Error for UrlSchemeError {}

/// Current system default-handler status for a URL scheme, returned by
/// [`AppHandle::url_scheme_status`](crate::AppHandle::url_scheme_status).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct UrlSchemeStatus {
    /// The application currently registered as the default handler for the scheme, if any.
    pub handler: Option<UrlSchemeHandler>,
    /// Whether this build and environment can claim the scheme at runtime.
    pub can_claim: bool,
}

/// Information about the application currently registered to handle a URL scheme.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct UrlSchemeHandler {
    /// Human-readable application name (for example `CFBundleDisplayName` on macOS, `.desktop`
    /// `Name=` on Linux, or registry/executable name on Windows), when available.
    pub name: Option<String>,
    /// Path to the handler's `.app` bundle (macOS), executable or `.desktop` file (Linux), or
    /// executable (Windows), when available.
    pub path: Option<PathBuf>,
    /// Platform identifier for the handler (macOS bundle identifier, Linux desktop file ID such as
    /// `org.example.App.desktop`, or Windows registry key), when available.
    pub id: Option<String>,
    /// `true` when this handler refers to the currently running application.
    pub is_current_app: bool,
}

/// Outcome of [`AppHandle::restore_url_scheme`](crate::AppHandle::restore_url_scheme) or
/// [`AppHandle::unregister_url_scheme`](crate::AppHandle::unregister_url_scheme).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UrlSchemeRestore {
    /// The previous handler was restored or this app's per-user registration was removed.
    Restored,
    /// Another application is currently the default handler for the scheme, so the system
    /// registration was left untouched.
    NotCurrentDefault,
}

#[doc(hidden)] pub const MAX_LEN: usize = 256;

/// Whether `scheme` has RFC 3986's scheme characters: a letter first, then letters, digits,
/// `+`, `-` or `.` (no `:` or `//`).
#[doc(hidden)] pub fn is_scheme(scheme: &str) -> bool {
    !scheme.is_empty()
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// `scheme` lowercased, when it's a URL scheme (RFC 3986: `ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )`).
#[doc(hidden)] pub fn check(scheme: &str) -> Result<String, UrlSchemeError> {
    if scheme.len() <= MAX_LEN && is_scheme(scheme) {
        Ok(scheme.to_ascii_lowercase())
    } else {
        Err(UrlSchemeError::Invalid)
    }
}

#[doc(hidden)] pub struct Slot<T> {
    result: Option<Result<T, UrlSchemeError>>,
    waker: Option<Waker>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self { result: None, waker: None }
    }
}

/// Where an async URL scheme operation's answer goes; any thread may send it, once.
#[doc(hidden)] pub struct Reply<T>(#[doc(hidden)] pub Arc<Mutex<Slot<T>>>);

impl<T> Clone for Reply<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Reply<T> {
    #[doc(hidden)] pub fn send(&self, result: Result<T, UrlSchemeError>) {
        let waker = {
            let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if slot.result.is_some() {
                return;
            }
            slot.result = Some(result);
            slot.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

#[doc(hidden)] pub fn poll_slot<T>(slot: &Arc<Mutex<Slot<T>>>, cx: &mut Context<'_>) -> Poll<Result<T, UrlSchemeError>> {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    match guard.result.take() {
        Some(result) => Poll::Ready(result),
        None => {
            guard.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

/// A URL scheme operation queued on a `Tx` by an `AppHandle` method.
#[derive(Clone)]
#[doc(hidden)] pub enum Request {
    Register {
        scheme: String,
        reply: Reply<()>,
    },
    Status {
        scheme: String,
        reply: Reply<UrlSchemeStatus>,
    },
    Claim {
        scheme: String,
        reply: Reply<UrlSchemeRestoreToken>,
    },
    Restore {
        scheme: String,
        previous: Option<UrlSchemeRestoreToken>,
        reply: Reply<UrlSchemeRestore>,
    },
}

impl Request {
    #[doc(hidden)] pub fn fail_dropped(self) {
        let err = || UrlSchemeError::Failed("the app ended before the request ran".into());
        match self {
            Self::Register { reply, .. } => reply.send(Err(err())),
            Self::Status { reply, .. } => reply.send(Err(err())),
            Self::Claim { reply, .. } => reply.send(Err(err())),
            Self::Restore { reply, .. } => reply.send(Err(err())),
        }
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Register { scheme, .. } => {
                f.debug_struct("Register").field("scheme", scheme).finish_non_exhaustive()
            }
            Self::Status { scheme, .. } => {
                f.debug_struct("Status").field("scheme", scheme).finish_non_exhaustive()
            }
            Self::Claim { scheme, .. } => {
                f.debug_struct("Claim").field("scheme", scheme).finish_non_exhaustive()
            }
            Self::Restore { scheme, previous, .. } => f
                .debug_struct("Restore")
                .field("scheme", scheme)
                .field("has_previous", &previous.is_some())
                .finish_non_exhaustive(),
        }
    }
}


impl UrlSchemeHandler {
    #[doc(hidden)]
    pub fn from_parts(name: Option<String>, path: Option<PathBuf>, id: Option<String>, is_current_app: bool) -> Self {
        Self { name, path, id, is_current_app }
    }
}
impl UrlSchemeStatus {
    #[doc(hidden)]
    pub fn from_parts(handler: Option<UrlSchemeHandler>, can_claim: bool) -> Self {
        Self { handler, can_claim }
    }
}
