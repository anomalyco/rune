//! Lazy `OnceLock` dispatch tables and unified registration probes for desktop shell services
//! (`Share`, `UserPresence`, `Clipboard`, `PopupMenu`, `FileDialog`, `NativeMenu`, `Shortcuts`,
//! and `DragOut`).
//!
//! When an application never uses a desktop shell service (for example a lean single-window app),
//! Thin LTO folds its `OnceLock::get()` slot to `None` and dead-strips the platform transport,
//! worker, and OS dialog/menu/shortcut bindings automatically with zero feature-flag friction.

use super::HookSlot;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::runtime::Waker;

/// Dispatch table for native share-sheet presentation and macOS picker teardown (`Tx::share`,
/// `Share::new`, `Share::default`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
struct ShareHooks {
    show_in_window:
        fn(&mut crate::runtime::RuntimeCore, Option<&winit::window::Window>, Waker) -> bool,
    #[cfg(target_os = "macos")]
    forget_native: fn(&crate::share::Sharing),
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
static SHARE_HOOK: HookSlot<ShareHooks> = HookSlot::new();

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
static SHARE_HOOK: HookSlot<()> = HookSlot::new();

/// Registers the share-sheet host hooks on first `Share` or `Tx::share` use.
#[inline]
pub(crate) fn register_share() {
    if SHARE_HOOK.get().is_some() {
        return;
    }
    register_share_cold();
}

#[cold]
#[inline(never)]
fn register_share_cold() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    SHARE_HOOK.register(ShareHooks {
        show_in_window: crate::share::show_in_window_impl,
        #[cfg(target_os = "macos")]
        forget_native: crate::share::macos::forget,
    });
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    SHARE_HOOK.register(());
}

/// Returns whether any `Share` or `Tx::share` entrypoint has registered the share-sheet hook.
#[inline(always)]
pub(crate) fn share_registered() -> bool {
    SHARE_HOOK.get().is_some()
}

/// Dispatches native share-sheet presentation through `SHARE_HOOK`; no-op when unregistered.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
pub(crate) fn share_show_in_window(
    rt: &mut crate::runtime::RuntimeCore,
    window: Option<&winit::window::Window>,
    wake: impl FnOnce() -> Waker,
) -> bool {
    let Some(h) = SHARE_HOOK.get() else {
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
pub(crate) fn share_forget_native(sharing: &crate::share::Sharing) {
    if let Some(h) = SHARE_HOOK.get() {
        (h.forget_native)(sharing);
    }
}

/// Latch marking that `Tx::request_user_presence` or `UserPresenceOptions` was used in this
/// process so desktop host refuse/cancel paths fold to no-ops when unused.
static USER_PRESENCE_HOOK: HookSlot<()> = HookSlot::new();

/// Registers the user-presence verification hook on first `UserPresenceOptions` or
/// `Tx::request_user_presence` use.
#[inline]
pub(crate) fn register_user_presence() {
    if USER_PRESENCE_HOOK.get().is_some() {
        return;
    }
    register_user_presence_cold();
}

#[cold]
#[inline(never)]
fn register_user_presence_cold() {
    USER_PRESENCE_HOOK.register(());
}

/// Returns whether any user-presence API has registered `USER_PRESENCE_HOOK`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline(always)]
pub(crate) fn user_presence_registered() -> bool {
    USER_PRESENCE_HOOK.get().is_some()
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
