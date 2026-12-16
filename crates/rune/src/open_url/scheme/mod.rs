//! Inspect, claim, restore, and unregister the system's default handler for a custom URL scheme:
//! [`AppHandle::url_scheme_status`](crate::AppHandle::url_scheme_status),
//! [`AppHandle::register_url_scheme`](crate::AppHandle::register_url_scheme),
//! [`AppHandle::claim_url_scheme`](crate::AppHandle::claim_url_scheme),
//! [`AppHandle::restore_url_scheme`](crate::AppHandle::restore_url_scheme), and
//! [`AppHandle::unregister_url_scheme`](crate::AppHandle::unregister_url_scheme).
//!
//! Declaring a scheme (`CFBundleURLTypes` in `Info.plist`, a `.desktop` entry, or an installer
//! registry entry) doesn't always take it from an app that already handles it. These methods
//! inspect or update the default handler while the app runs. Every request routes through the UI
//! thread as an `AppHandle::update`, so headless runs and tests record requests and operate
//! against an in-memory map instead of modifying host OS handlers
//! ([`crate::Runtime::take_url_scheme_requests`],
//! [`crate::Runtime::take_url_scheme_restore_requests`]).
//!
//! - **macOS**: queries `NSWorkspace`'s `URLForApplicationToOpenURL:` and inspects `NSBundle`
//!   metadata on the UI thread; claims and restores via
//!   `setDefaultApplicationAtURL:toOpenURLsWithScheme:completionHandler:` (macOS 12+ `.app` bundle).
//! - **Windows**: reads `HKCU\Software\Classes\<scheme>` falling back to `HKCR\<scheme>`, and
//!   writes/restores/deletes `HKCU\Software\Classes\<scheme>` off the UI thread.
//! - **Linux**: discovers existing `$XDG_DATA_HOME/applications` / `$XDG_DATA_DIRS/applications`
//!   `.desktop` files (reusing packaged/Nix installs without shadowing), creates or updates a
//!   per-user `.desktop` entry when needed, and sets/restores `[Default Applications]` via
//!   `xdg-mime` with an atomic `0o600` `$XDG_CONFIG_HOME/mimeapps.list` fallback, off the UI
//!   thread.
//! - **Other platforms** (web, iOS, Android): `url_scheme_status` reports `can_claim: false` and
//!   `handler: None`; claiming, registering, and restoring return [`UrlSchemeError::Unsupported`].

use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

#[cfg(all(feature = "desktop-shell", any(test, target_os = "linux")))]
pub(crate) mod linux;
#[cfg(all(feature = "desktop-shell", any(test, target_os = "macos")))]
mod macos;
pub(crate) mod token;
#[cfg(all(feature = "desktop-shell", any(test, target_os = "windows")))]
mod windows;
#[cfg(all(feature = "desktop-shell", any(test, target_os = "linux")))]
mod xdg;

#[cfg(all(feature = "desktop-shell", test))]
mod tests;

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

const MAX_LEN: usize = 256;

/// Whether `scheme` has RFC 3986's scheme characters: a letter first, then letters, digits,
/// `+`, `-` or `.` (no `:` or `//`).
pub(crate) fn is_scheme(scheme: &str) -> bool {
    !scheme.is_empty()
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// `scheme` lowercased, when it's a URL scheme (RFC 3986: `ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )`).
pub(crate) fn check(scheme: &str) -> Result<String, UrlSchemeError> {
    if scheme.len() <= MAX_LEN && is_scheme(scheme) {
        Ok(scheme.to_ascii_lowercase())
    } else {
        Err(UrlSchemeError::Invalid)
    }
}

struct Slot<T> {
    result: Option<Result<T, UrlSchemeError>>,
    waker: Option<Waker>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self { result: None, waker: None }
    }
}

/// Where an async URL scheme operation's answer goes; any thread may send it, once.
pub(crate) struct Reply<T>(Arc<Mutex<Slot<T>>>);

impl<T> Clone for Reply<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Reply<T> {
    pub(crate) fn send(&self, result: Result<T, UrlSchemeError>) {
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

fn poll_slot<T>(slot: &Arc<Mutex<Slot<T>>>, cx: &mut Context<'_>) -> Poll<Result<T, UrlSchemeError>> {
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
pub(crate) enum Request {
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
    fn fail_dropped(self) {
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

/// Holds a queued request inside an `AppHandle::update_if` closure; answers `Failed` if the
/// update is dropped without running.
struct Pending(Option<Request>);

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(request) = self.0.take() {
            request.fail_dropped();
        }
    }
}

/// The answer to [`AppHandle::register_url_scheme`](crate::AppHandle::register_url_scheme).
/// Await it from any executor; it doesn't need the UI thread.
#[must_use = "the scheme is claimed either way; await this to learn whether it worked"]
pub struct RegisterUrlScheme {
    slot: Arc<Mutex<Slot<()>>>,
}

impl Future for RegisterUrlScheme {
    type Output = Result<(), UrlSchemeError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        poll_slot(&self.slot, cx)
    }
}

/// The answer to [`AppHandle::url_scheme_status`](crate::AppHandle::url_scheme_status).
/// Await it from any executor; it doesn't need the UI thread.
#[must_use = "await this to read the URL scheme's default-handler status"]
pub struct UrlSchemeStatusFuture {
    slot: Arc<Mutex<Slot<UrlSchemeStatus>>>,
}

impl Future for UrlSchemeStatusFuture {
    type Output = Result<UrlSchemeStatus, UrlSchemeError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        poll_slot(&self.slot, cx)
    }
}

/// The answer to [`AppHandle::claim_url_scheme`](crate::AppHandle::claim_url_scheme).
/// Await it from any executor; it doesn't need the UI thread.
#[must_use = "the scheme is claimed either way; await this to get the restore token or error"]
pub struct ClaimUrlScheme {
    slot: Arc<Mutex<Slot<UrlSchemeRestoreToken>>>,
}

impl Future for ClaimUrlScheme {
    type Output = Result<UrlSchemeRestoreToken, UrlSchemeError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        poll_slot(&self.slot, cx)
    }
}

/// The answer to [`AppHandle::restore_url_scheme`](crate::AppHandle::restore_url_scheme) and
/// [`AppHandle::unregister_url_scheme`](crate::AppHandle::unregister_url_scheme).
/// Await it from any executor; it doesn't need the UI thread.
#[must_use = "await this to learn whether the URL scheme handler was restored"]
pub struct RestoreUrlScheme {
    slot: Arc<Mutex<Slot<UrlSchemeRestore>>>,
}

impl Future for RestoreUrlScheme {
    type Output = Result<UrlSchemeRestore, UrlSchemeError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        poll_slot(&self.slot, cx)
    }
}

fn enqueue<S: 'static>(handle: &crate::AppHandle<S>, request: Request) {
    let mut pending = Pending(Some(request));
    handle.update_if(move |_, tx| {
        if let Some(req) = pending.0.take() {
            tx.cold_mut().url_schemes.push(req);
        }
        false
    });
}

impl<S: 'static> crate::AppHandle<S> {
    /// Make this app the system's default handler for `scheme` (`"myapp"`, without `:` or `//`),
    /// so `myapp://` links reach [`App::on_open_url`](crate::App::on_open_url) even when another
    /// app handled the scheme before: for an app replacing another under the same scheme, or a
    /// "make this my default" setting. Callable from any thread; the request runs on the UI
    /// thread as an [`AppHandle::update`](crate::AppHandle::update) does, and the returned future
    /// answers it.
    ///
    /// - **macOS 12 and later**: `NSWorkspace` makes the running `.app` bundle the scheme's
    ///   default handler. The system may ask the user to confirm; the answer arrives once it's
    ///   settled. A binary not running from a bundle, or an older macOS, gets
    ///   [`UrlSchemeError::Unsupported`]. Keep declaring the scheme in `Info.plist`.
    /// - **Windows**: writes `HKEY_CURRENT_USER\Software\Classes\<scheme>` (`URL Protocol`, and
    ///   `shell\open\command` running this executable with the link), replacing what another app
    ///   wrote there for the user.
    /// - **Linux**: reuses an installed `<app-id>.desktop` declaring `x-scheme-handler/<scheme>`
    ///   when present, or atomically writes/updates `$XDG_DATA_HOME/applications/<app-id>.desktop`,
    ///   and sets `[Default Applications]` via `xdg-mime` with an atomic `mimeapps.list` fallback.
    /// - **Web, iOS, Android**: [`UrlSchemeError::Unsupported`], so the app can fall back.
    ///
    /// Headless runs and tests don't touch the system: they record the scheme for
    /// [`Runtime::take_url_scheme_requests`](crate::Runtime::take_url_scheme_requests) and answer
    /// `Ok(())`.
    ///
    /// To capture the previous handler so it can be restored later, prefer
    /// [`Self::claim_url_scheme`].
    pub fn register_url_scheme(&self, scheme: &str) -> RegisterUrlScheme {
        let slot = Arc::new(Mutex::new(Slot::default()));
        let reply = Reply(slot.clone());
        match check(scheme) {
            Err(e) => reply.send(Err(e)),
            Ok(scheme) => enqueue(self, Request::Register { scheme, reply }),
        }
        RegisterUrlScheme { slot }
    }

    /// Queries the system's current default handler for `scheme` (`"myapp"`, without `:` or `//`)
    /// and whether this build can claim the scheme at runtime.
    ///
    /// Callable from any thread; headless runs and tests answer from the runtime's in-memory
    /// handler map without touching the host OS.
    pub fn url_scheme_status(&self, scheme: &str) -> UrlSchemeStatusFuture {
        let slot = Arc::new(Mutex::new(Slot::default()));
        let reply = Reply(slot.clone());
        match check(scheme) {
            Err(e) => reply.send(Err(e)),
            Ok(scheme) => enqueue(self, Request::Status { scheme, reply }),
        }
        UrlSchemeStatusFuture { slot }
    }

    /// Snapshots the prior default handler for `scheme` and makes this app the system's default
    /// handler, returning an opaque [`UrlSchemeRestoreToken`] that can be persisted (for example
    /// via `Display`/`FromStr` or `serde` when the `json` feature is enabled) and later passed to
    /// [`Self::restore_url_scheme`].
    ///
    /// Headless runs and tests record the scheme for
    /// [`Runtime::take_url_scheme_requests`](crate::Runtime::take_url_scheme_requests) and update
    /// the in-memory handler map without touching the host OS.
    pub fn claim_url_scheme(&self, scheme: &str) -> ClaimUrlScheme {
        let slot = Arc::new(Mutex::new(Slot::default()));
        let reply = Reply(slot.clone());
        match check(scheme) {
            Err(e) => reply.send(Err(e)),
            Ok(scheme) => enqueue(self, Request::Claim { scheme, reply }),
        }
        ClaimUrlScheme { slot }
    }

    /// Restores the previous default handler captured by [`Self::claim_url_scheme`], or removes
    /// this app's per-user registration when `previous` is `None`.
    ///
    /// Always checks whether this app is currently the default handler first: if another
    /// application has taken over `scheme`, returns `Ok(UrlSchemeRestore::NotCurrentDefault)`
    /// without modifying system registrations.
    pub fn restore_url_scheme(
        &self,
        scheme: &str,
        previous: Option<&UrlSchemeRestoreToken>,
    ) -> RestoreUrlScheme {
        let slot = Arc::new(Mutex::new(Slot::default()));
        let reply = Reply(slot.clone());
        match check(scheme) {
            Err(e) => reply.send(Err(e)),
            Ok(scheme) => enqueue(
                self,
                Request::Restore { scheme, previous: previous.cloned(), reply },
            ),
        }
        RestoreUrlScheme { slot }
    }

    /// Removes this app's per-user default registration for `scheme` if this app is still the
    /// current default handler. Alias for `self.restore_url_scheme(scheme, None)`.
    pub fn unregister_url_scheme(&self, scheme: &str) -> RestoreUrlScheme {
        self.restore_url_scheme(scheme, None)
    }
}

/// Constructs a synthetic `UrlSchemeHandler` representing the running app for headless runs.
pub(crate) fn headless_current_handler() -> UrlSchemeHandler {
    let id = crate::tooling::app_id().map(str::to_owned);
    UrlSchemeHandler {
        name: id.clone().or_else(|| Some("current-app".to_owned())),
        path: None,
        id,
        is_current_app: true,
    }
}

/// Handles a URL scheme request against `host`'s headless in-memory state without touching the OS.
pub(crate) fn dispatch_headless(host: &mut crate::runtime::HostState, request: Request) {
    match request {
        Request::Register { scheme, reply } => {
            host.push_url_scheme_request(scheme.clone());
            host.set_headless_url_scheme_handler(scheme, Some(headless_current_handler()));
            reply.send(Ok(()));
        }
        Request::Status { scheme, reply } => {
            let handler = host.headless_url_scheme_handler(&scheme).cloned();
            reply.send(Ok(UrlSchemeStatus { handler, can_claim: true }));
        }
        Request::Claim { scheme, reply } => {
            let previous = host
                .headless_url_scheme_handler(&scheme)
                .map(token::HeadlessHandlerSnapshot::from_handler);
            let restore_token = match UrlSchemeRestoreToken::encode(
                &scheme,
                &token::RestorePayload::Headless { previous },
            ) {
                Ok(token) => token,
                Err(e) => {
                    reply.send(Err(e));
                    return;
                }
            };
            host.push_url_scheme_request(scheme.clone());
            host.set_headless_url_scheme_handler(scheme, Some(headless_current_handler()));
            reply.send(Ok(restore_token));
        }
        Request::Restore { scheme, previous, reply } => {
            host.push_url_scheme_restore_request(scheme.clone());
            let prior_handler = match previous {
                Some(tok) => match tok.decode_for_scheme(&scheme) {
                    Ok(token::RestorePayload::Headless { previous }) => {
                        previous.map(token::HeadlessHandlerSnapshot::into_handler)
                    }
                    Ok(_) => {
                        reply.send(Err(UrlSchemeError::Failed(
                            "restore token is for a different platform".into(),
                        )));
                        return;
                    }
                    Err(e) => {
                        reply.send(Err(e));
                        return;
                    }
                },
                None => None,
            };
            let is_current = host
                .headless_url_scheme_handler(&scheme)
                .is_some_and(|h| h.is_current_app);
            if !is_current {
                reply.send(Ok(UrlSchemeRestore::NotCurrentDefault));
                return;
            }
            host.set_headless_url_scheme_handler(scheme, prior_handler);
            reply.send(Ok(UrlSchemeRestore::Restored));
        }
    }
}

/// Dispatches a URL scheme request to the active desktop OS backend.
pub(crate) fn dispatch_native(request: Request) {
    #[cfg(all(feature = "desktop-shell", target_os = "macos"))]
    match request {
        Request::Register { scheme, reply } => macos::register(scheme, reply),
        Request::Status { scheme, reply } => macos::status(scheme, reply),
        Request::Claim { scheme, reply } => macos::claim(scheme, reply),
        Request::Restore { scheme, previous, reply } => macos::restore(scheme, previous, reply),
    }
    #[cfg(all(feature = "desktop-shell", target_os = "windows"))]
    match request {
        Request::Register { scheme, reply } => windows::register(scheme, reply),
        Request::Status { scheme, reply } => windows::status(scheme, reply),
        Request::Claim { scheme, reply } => windows::claim(scheme, reply),
        Request::Restore { scheme, previous, reply } => windows::restore(scheme, previous, reply),
    }
    #[cfg(all(feature = "desktop-shell", target_os = "linux"))]
    match request {
        Request::Register { scheme, reply } => linux::register(scheme, reply),
        Request::Status { scheme, reply } => linux::status(scheme, reply),
        Request::Claim { scheme, reply } => linux::claim(scheme, reply),
        Request::Restore { scheme, previous, reply } => linux::restore(scheme, previous, reply),
    }
    #[cfg(not(all(feature = "desktop-shell", any(target_os = "macos", target_os = "windows", target_os = "linux"))))]
    {
        const MSG: &str =
            "this platform has no per-app default URL scheme handler Rune can manage";
        match request {
            Request::Register { reply, .. } => {
                reply.send(Err(UrlSchemeError::Unsupported(MSG.into())));
            }
            Request::Status { reply, .. } => {
                reply.send(Ok(UrlSchemeStatus { handler: None, can_claim: false }));
            }
            Request::Claim { reply, .. } => {
                reply.send(Err(UrlSchemeError::Unsupported(MSG.into())));
            }
            Request::Restore { reply, .. } => {
                reply.send(Err(UrlSchemeError::Unsupported(MSG.into())));
            }
        }
    }
}