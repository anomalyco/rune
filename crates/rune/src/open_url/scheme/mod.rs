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

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
#[cfg(all(feature = "desktop-shell", test))]
use std::task::Waker;
use std::task::{Context, Poll};

#[cfg(all(feature = "desktop-shell", any(test, target_os = "linux")))]
pub(crate) mod linux;
#[cfg(all(feature = "desktop-shell", any(test, target_os = "macos")))]
mod macos;
pub(crate) use rune_el::open_url::scheme::token;
#[cfg(all(feature = "desktop-shell", any(test, target_os = "windows")))]
mod windows;
#[cfg(all(feature = "desktop-shell", any(test, target_os = "linux")))]
mod xdg;

#[cfg(all(feature = "desktop-shell", test))]
mod tests;

pub use token::UrlSchemeRestoreToken;

pub use rune_el::open_url::scheme::{UrlSchemeError, UrlSchemeHandler, UrlSchemeRestore, UrlSchemeStatus};
#[cfg(all(feature = "desktop-shell", test))]
pub(crate) use rune_el::open_url::scheme::MAX_LEN;
pub(crate) use rune_el::open_url::scheme::{Reply, Request, Slot, check, is_scheme, poll_slot};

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
    let id = crate::app::app_id().map(str::to_owned);
    UrlSchemeHandler::from_parts(id.clone().or_else(|| Some("current-app".to_owned())), None, id, true)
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
            reply.send(Ok(UrlSchemeStatus::from_parts(handler, true)));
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
                reply.send(Ok(UrlSchemeStatus::from_parts(None, false)));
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