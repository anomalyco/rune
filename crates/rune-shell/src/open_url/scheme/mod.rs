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
use std::task::{Context, Poll, Waker};

#[cfg(all(feature = "desktop-shell", any(test, feature = "test-hooks", target_os = "linux")))]
#[doc(hidden)] pub mod linux;
#[cfg(all(feature = "desktop-shell", any(test, feature = "test-hooks", target_os = "macos")))]
#[doc(hidden)] pub mod macos;
#[doc(hidden)] pub use rune_el::open_url::scheme::token;
#[cfg(all(feature = "desktop-shell", any(test, feature = "test-hooks", target_os = "windows")))]
#[doc(hidden)] pub mod windows;
#[cfg(all(feature = "desktop-shell", any(test, feature = "test-hooks", target_os = "linux")))]
#[doc(hidden)] pub mod xdg;


pub use token::UrlSchemeRestoreToken;

pub use rune_el::open_url::scheme::{UrlSchemeError, UrlSchemeHandler, UrlSchemeRestore, UrlSchemeStatus};
#[cfg(all(feature = "desktop-shell", any(test, feature = "test-hooks")))]
#[doc(hidden)] pub use rune_el::open_url::scheme::{MAX_LEN, check};
#[cfg(all(
    feature = "desktop-shell",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
#[doc(hidden)] pub use rune_el::open_url::scheme::Reply;
#[doc(hidden)] pub use rune_el::open_url::scheme::{Request, is_scheme};

pub use crate::app::shell_hooks::{
    ClaimUrlScheme, RegisterUrlScheme, RestoreUrlScheme, UrlSchemeStatusFuture,
};

/// Constructs a synthetic `UrlSchemeHandler` representing the running app for headless runs.
#[doc(hidden)] pub fn headless_current_handler() -> UrlSchemeHandler {
    let id = crate::app::app_id().map(str::to_owned);
    UrlSchemeHandler::from_parts(id.clone().or_else(|| Some("current-app".to_owned())), None, id, true)
}

/// Handles a URL scheme request against `host`'s headless in-memory state without touching the OS.
#[doc(hidden)] pub fn dispatch_headless(host: &mut crate::runtime::HostState, request: Request) {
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
#[doc(hidden)] pub fn dispatch_native(request: Request) {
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
    dispatch_unsupported(request);
}

/// Resolves a URL scheme request without an active platform or headless handler so caller futures
/// always settle instead of staying pending.
#[doc(hidden)] pub fn dispatch_unsupported(request: Request) {
    const MSG: &str = "this platform has no per-app default URL scheme handler Rune can manage";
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

fn prepare_native<T>(
    scheme: &str,
    build: impl FnOnce(String, rune_el::open_url::scheme::Reply<T>) -> Request,
) -> Arc<Mutex<rune_el::open_url::scheme::Slot<T>>> {
    let slot = Arc::new(Mutex::new(rune_el::open_url::scheme::Slot::default()));
    let reply = rune_el::open_url::scheme::Reply(slot.clone());
    match rune_el::open_url::scheme::check(scheme) {
        Err(e) => reply.send(Err(e)),
        Ok(scheme) => dispatch_native(build(scheme, reply)),
    }
    slot
}

fn block_on_scheme<T, F>(mut fut: F) -> Result<T, UrlSchemeError>
where
    F: Future<Output = Result<T, UrlSchemeError>> + Unpin,
{
    #[cfg(target_arch = "wasm32")]
    {
        let mut cx = Context::from_waker(Waker::noop());
        match Pin::new(&mut fut).poll(&mut cx) {
            Poll::Ready(res) => res,
            Poll::Pending => Err(UrlSchemeError::Unsupported(
                "blocking URL scheme calls are not supported on this platform".into(),
            )),
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        struct ThreadWaker(std::thread::Thread);
        impl std::task::Wake for ThreadWaker {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
        let mut cx = Context::from_waker(&waker);
        loop {
            match Pin::new(&mut fut).poll(&mut cx) {
                Poll::Ready(res) => return res,
                Poll::Pending => std::thread::park(),
            }
        }
    }
}

/// Queries the system's current default handler for `scheme` (`"myapp"`, without `:` or `//`)
/// without requiring a running `App` or event loop.
///
/// Unlike `AppHandle::url_scheme_status`, this talks directly to the host OS backend instead of
/// routing through a runtime's UI thread or headless in-memory map. On macOS, call from the main
/// thread (as AppKit's `NSWorkspace` requires).
pub fn url_scheme_status(scheme: &str) -> UrlSchemeStatusFuture {
    UrlSchemeStatusFuture {
        slot: prepare_native(scheme, |scheme, reply| Request::Status { scheme, reply }),
    }
}

/// Makes this executable or `.app` bundle the system's default handler for `scheme` without
/// requiring a running `App`.
///
/// On macOS, call from the main thread. For a running app (including headless tests), prefer
/// `AppHandle::register_url_scheme`.
pub fn register_url_scheme(scheme: &str) -> RegisterUrlScheme {
    RegisterUrlScheme {
        slot: prepare_native(scheme, |scheme, reply| Request::Register { scheme, reply }),
    }
}

/// Snapshots the prior default handler for `scheme` and makes this app the system's default
/// handler without requiring a running `App`, returning a serializable [`UrlSchemeRestoreToken`].
///
/// On macOS, call from the main thread.
pub fn claim_url_scheme(scheme: &str) -> ClaimUrlScheme {
    ClaimUrlScheme {
        slot: prepare_native(scheme, |scheme, reply| Request::Claim { scheme, reply }),
    }
}

/// Restores the previous default handler captured by [`claim_url_scheme`], or removes this app's
/// per-user registration when `previous` is `None`, without requiring a running `App`.
///
/// If another application currently owns `scheme`, returns
/// `Ok(UrlSchemeRestore::NotCurrentDefault)` without modifying system registrations. On macOS,
/// call from the main thread; restoring a `Some` token when this app is still the default also
/// requires the main queue's run loop to be serviced.
pub fn restore_url_scheme(
    scheme: &str,
    previous: Option<&UrlSchemeRestoreToken>,
) -> RestoreUrlScheme {
    RestoreUrlScheme {
        slot: prepare_native(scheme, |scheme, reply| Request::Restore {
            scheme,
            previous: previous.cloned(),
            reply,
        }),
    }
}

/// Removes this app's per-user default registration for `scheme` if this app is still the current
/// default handler, without requiring a running `App`. Alias for `restore_url_scheme(scheme, None)`.
pub fn unregister_url_scheme(scheme: &str) -> RestoreUrlScheme {
    restore_url_scheme(scheme, None)
}

/// Blocking variant of [`url_scheme_status`] for CLI helpers and uninstall hooks that exit without
/// starting an async executor or event loop.
pub fn url_scheme_status_blocking(scheme: &str) -> Result<UrlSchemeStatus, UrlSchemeError> {
    block_on_scheme(url_scheme_status(scheme))
}

/// Blocking variant of [`register_url_scheme`] for CLI helpers that run without an event loop.
pub fn register_url_scheme_blocking(scheme: &str) -> Result<(), UrlSchemeError> {
    block_on_scheme(register_url_scheme(scheme))
}

/// Blocking variant of [`claim_url_scheme`] for CLI helpers that run without an event loop.
pub fn claim_url_scheme_blocking(scheme: &str) -> Result<UrlSchemeRestoreToken, UrlSchemeError> {
    block_on_scheme(claim_url_scheme(scheme))
}

/// Blocking variant of [`restore_url_scheme`] for CLI helpers and uninstall hooks.
///
/// On macOS, passing `Some(token)` when this app is the current default dispatches onto the main
/// queue, so avoid blocking the main thread on it without an active run loop.
pub fn restore_url_scheme_blocking(
    scheme: &str,
    previous: Option<&UrlSchemeRestoreToken>,
) -> Result<UrlSchemeRestore, UrlSchemeError> {
    block_on_scheme(restore_url_scheme(scheme, previous))
}

/// Blocking variant of [`unregister_url_scheme`] for uninstall hooks that run without an `App` or
/// event loop. Leaves the system untouched and returns `Ok(UrlSchemeRestore::NotCurrentDefault)`
/// when another application owns `scheme`.
pub fn unregister_url_scheme_blocking(scheme: &str) -> Result<UrlSchemeRestore, UrlSchemeError> {
    block_on_scheme(unregister_url_scheme(scheme))
}

#[cfg(test)]
mod tests;
