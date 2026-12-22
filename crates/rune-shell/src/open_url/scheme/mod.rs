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

#[cfg(all(feature = "desktop-shell", any(test, feature = "test-hooks")))]
#[allow(unused_imports)] use std::future::Future;
#[cfg(all(feature = "desktop-shell", any(test, feature = "test-hooks")))]
#[allow(unused_imports)] use std::pin::Pin;
#[cfg(all(feature = "desktop-shell", any(test, feature = "test-hooks")))]
#[allow(unused_imports)] use std::sync::Arc;
#[cfg(all(feature = "desktop-shell", any(test, feature = "test-hooks")))]
#[allow(unused_imports)] use std::task::{Context, Poll, Waker};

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
#[cfg(not(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(any(feature = "tooling", feature = "hot", feature = "test-hooks", test)),
)))]
#[doc(hidden)] pub fn headless_current_handler() -> UrlSchemeHandler {
    let id = crate::app::app_id().map(str::to_owned);
    UrlSchemeHandler::from_parts(id.clone().or_else(|| Some("current-app".to_owned())), None, id, true)
}

/// Handles a URL scheme request against `host`'s headless in-memory state without touching the OS.
#[cfg(not(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(any(feature = "tooling", feature = "hot", feature = "test-hooks", test)),
)))]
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

/// Resolves URL scheme requests as unsupported on default browser `wasm32-unknown-unknown` builds
/// (matching [`dispatch_native`] and lean `host_hooks_bootstrap`), avoiding headless handler and
/// restore-token codegen when `tooling`, `hot`, `test-hooks`, and `test` are off.
#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(any(feature = "tooling", feature = "hot", feature = "test-hooks", test)),
))]
#[inline]
#[doc(hidden)] pub fn dispatch_headless(_host: &mut crate::runtime::HostState, request: Request) {
    dispatch_unsupported(request);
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

#[cfg(test)]
#[path = "headless_gate_fast_tests.rs"]
mod headless_gate_fast_tests;
