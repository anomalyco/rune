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
    forget_native: fn(&crate::share::Sharing),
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
pub(crate) fn share_registered() -> bool {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    if SHARE_HOOK.get().is_some() {
        return true;
    }
    crate::el::used::share_used()
}

/// Dispatches native share-sheet presentation through `SHARE_HOOK`; no-op when unregistered.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
pub(crate) fn share_show_in_window(
    rt: &mut crate::runtime::RuntimeCore,
    window: Option<&winit::window::Window>,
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
    (h.show_in_window)(rt, window.map(|w| w as &dyn Any), wake())
}

/// Tears down any macOS `NSSharingServicePicker` owned by `sharing` if `SHARE_HOOK` is active.
#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn share_forget_native(sharing: &crate::share::Sharing) {
    if let Some(h) = share_hooks() {
        (h.forget_native)(sharing);
    }
}

/// Returns whether any user-presence API has latched `USED_USER_PRESENCE`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline(always)]
pub(crate) fn user_presence_registered() -> bool {
    crate::el::used::user_presence_used()
}

/// Returns whether `CLIPBOARD_HOOK` has been registered in this process.
#[cfg(test)]
#[inline(always)]
pub(crate) fn clipboard_registered() -> bool {
    crate::clipboard::clipboard_hook_registered()
}

/// Returns whether `CLIPBOARD_WATCH_HOOK` has been registered in this process.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[inline(always)]
pub(crate) fn clipboard_watch_registered() -> bool {
    crate::clipboard::watch::clipboard_watch_hook_registered()
}

/// Returns whether `POPUP_MENU_HOOK` has been registered in this process.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[inline(always)]
pub(crate) fn popup_menu_registered() -> bool {
    crate::popup_menu::popup_menu_hook_registered()
}

/// Returns whether `FILE_DIALOG_HOOK` has been registered in this process.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[inline(always)]
pub(crate) fn file_dialog_registered() -> bool {
    crate::file_dialog::file_dialog_hook_registered()
}

/// Returns whether `NATIVE_MENU_HOOK` has been registered in this process.
#[cfg(test)]
#[inline(always)]
pub(crate) fn native_menu_registered() -> bool {
    crate::native_menu::native_menu_hook_registered()
}

/// Returns whether `SHORTCUTS_HOOK` has been registered in this process.
#[cfg(test)]
#[inline(always)]
pub(crate) fn shortcuts_registered() -> bool {
    crate::shortcuts::shortcuts_hook_registered()
}

/// Returns whether `DRAG_OUT_HOOK` has been registered in this process.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[inline(always)]
pub(crate) fn drag_out_registered() -> bool {
    crate::drag_out::drag_out_hook_registered()
}
