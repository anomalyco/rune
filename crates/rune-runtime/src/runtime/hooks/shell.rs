//! Lazy `OnceLock` dispatch tables and unified registration probes for desktop shell services
//! (`Share`, `UserPresence`, `Clipboard`, `PopupMenu`, `FileDialog`, `NativeMenu`, `Shortcuts`,
//! and `DragOut`).
//!
//! When an application never uses a desktop shell service (for example a lean single-window app),
//! Thin LTO folds its `OnceLock::get()` slot to `None` and dead-strips the platform transport,
//! worker, and OS dialog/menu/shortcut bindings automatically with zero feature-flag friction.

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use std::any::Any;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::HookSlot;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::runtime::Waker;

/// Dispatch table for native share-sheet presentation and macOS picker teardown (`Tx::share`,
/// `Share::new`, `Share::default`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
struct ShareHooks {
    show_in_window: fn(&mut crate::runtime::RuntimeCore, Option<&dyn Any>, Waker) -> bool,
    #[cfg(target_os = "macos")]
    forget_native: fn(&rune_el::runtime_pods::share::Sharing),
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
static SHARE_HOOK: HookSlot<ShareHooks> = HookSlot::new();

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cold]
#[inline(never)]
fn register_share_cold() {
    let host = crate::runtime::host_hooks::share_host();
    SHARE_HOOK.register(ShareHooks {
        show_in_window: host.show_in_window,
        #[cfg(target_os = "macos")]
        forget_native: host.forget_native,
    });
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(always)]
fn share_hooks() -> Option<&'static ShareHooks> {
    if let Some(h) = SHARE_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::share_used() {
        register_share_cold();
        return SHARE_HOOK.get();
    }
    None
}

/// Returns whether any `Share` or `Tx::share` entrypoint has latched the share-sheet hook.
#[inline(always)]
#[doc(hidden)] pub fn share_registered() -> bool {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    if SHARE_HOOK.get().is_some() {
        return true;
    }
    crate::el::used::share_used()
}

/// Dispatches native share-sheet presentation through `SHARE_HOOK`; no-op when unregistered.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
#[doc(hidden)] pub fn share_show_in_window(
    rt: &mut crate::runtime::RuntimeCore,
    window: Option<&dyn Any>,
    wake: impl FnOnce() -> Waker,
) -> bool {
    let Some(h) = share_hooks() else {
        debug_assert!(
            !rt.share_requested(),
            "Tx::share requested without SHARE_HOOK registered"
        );
        return false;
    };
    if !rt.share_requested() {
        return false;
    }
    (h.show_in_window)(rt, window, wake())
}

/// Tears down any macOS `NSSharingServicePicker` owned by `sharing` if `SHARE_HOOK` is active.
#[cfg(target_os = "macos")]
#[inline]
#[doc(hidden)] pub fn share_forget_native(sharing: &rune_el::runtime_pods::share::Sharing) {
    if let Some(h) = share_hooks() {
        (h.forget_native)(sharing);
    }
}


/// Dispatch table for native in-app auth-session presentation and macOS session teardown
/// (`Tx::open_auth`, `Tx::open_auth_with`, `AuthSessionOptions::new`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
struct AuthSessionHooks {
    show_in_window: fn(&mut crate::runtime::RuntimeCore, Option<&dyn Any>, Waker) -> bool,
    #[cfg(target_os = "macos")]
    forget_native: fn(&rune_el::runtime_pods::auth_session::AuthSessions),
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
static AUTH_SESSION_HOOK: HookSlot<AuthSessionHooks> = HookSlot::new();

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cold]
#[inline(never)]
fn register_auth_session_cold() {
    let host = crate::runtime::host_hooks::auth_session_host();
    AUTH_SESSION_HOOK.register(AuthSessionHooks {
        show_in_window: host.show_in_window,
        #[cfg(target_os = "macos")]
        forget_native: host.forget_native,
    });
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(always)]
fn auth_session_hooks() -> Option<&'static AuthSessionHooks> {
    if let Some(h) = AUTH_SESSION_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::auth_session_used() {
        register_auth_session_cold();
        return AUTH_SESSION_HOOK.get();
    }
    None
}

/// Returns whether any `AuthSessionOptions` or `Tx::open_auth*` entrypoint has latched the hook.
#[inline(always)]
#[doc(hidden)] pub fn auth_session_registered() -> bool {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    if AUTH_SESSION_HOOK.get().is_some() {
        return true;
    }
    crate::el::used::auth_session_used()
}

/// Dispatches native auth-session presentation through `AUTH_SESSION_HOOK`; no-op when unregistered.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
#[doc(hidden)] pub fn auth_session_show_in_window(
    rt: &mut crate::runtime::RuntimeCore,
    window: Option<&dyn Any>,
    wake: impl FnOnce() -> Waker,
) -> bool {
    let Some(h) = auth_session_hooks() else {
        debug_assert!(
            !rt.auth_session_requested(),
            "Tx::open_auth requested without AUTH_SESSION_HOOK registered"
        );
        return false;
    };
    if !rt.auth_session_requested() {
        return false;
    }
    (h.show_in_window)(rt, window, wake())
}

/// Cancels any macOS `ASWebAuthenticationSession` owned by `sessions` if `AUTH_SESSION_HOOK` is active.
#[cfg(target_os = "macos")]
#[inline]
#[doc(hidden)] pub fn auth_session_forget_native(
    sessions: &rune_el::runtime_pods::auth_session::AuthSessions,
) {
    if let Some(h) = auth_session_hooks() {
        (h.forget_native)(sessions);
    }
}

/// Returns whether any user-presence API has latched `USED_USER_PRESENCE`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline(always)]
#[doc(hidden)] pub fn user_presence_registered() -> bool {
    crate::el::used::user_presence_used()
}

/// Returns whether any payment-sheet API has latched `USED_PAYMENT`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline(always)]
#[doc(hidden)] pub fn payment_registered() -> bool {
    crate::el::used::payment_used()
}
