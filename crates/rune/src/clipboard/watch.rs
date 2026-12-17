//! Host event-loop integration for [`on_changed`], [`App::on_clipboard_change`](crate::App::on_clipboard_change),
//! and [`WindowSpec::on_clipboard_change`](crate::WindowSpec::on_clipboard_change).

pub use rune_transfer::clipboard::ClipboardSubscription;
#[cfg(target_os = "android")]
pub(crate) use rune_transfer::clipboard::watch::notify_external_revision;
#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
pub(crate) use rune_transfer::clipboard::watch::{
    is_wayland_focused_active, notify_wayland_focused_selection,
};

/// [`App::on_clipboard_change`](crate::App::on_clipboard_change)'s UI-thread hook signature.
pub(crate) type OnClipboardChange<S> = fn(&mut S, &mut crate::Tx);

#[cfg(not(target_arch = "wasm32"))]
type WatchSubscribeFn = fn(Box<dyn Fn() + Send + Sync>) -> Box<dyn std::any::Any + Send>;

#[cfg(not(target_arch = "wasm32"))]
static CLIPBOARD_WATCH_HOOK: crate::runtime::hooks::HookSlot<WatchSubscribeFn> =
    crate::runtime::hooks::HookSlot::new();

#[cfg(not(target_arch = "wasm32"))]
fn subscribe_boxed(cb: Box<dyn Fn() + Send + Sync>) -> Box<dyn std::any::Any + Send> {
    super::register_clipboard();
    super::ensure_host_hooks();
    Box::new(rune_transfer::clipboard::on_changed(cb))
}

/// Registers the OS clipboard-change watcher hook on first `on_changed` or
/// `App::on_clipboard_change` / `WindowSpec::on_clipboard_change` use.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn register_clipboard_watch() {
    if CLIPBOARD_WATCH_HOOK.get().is_some() {
        return;
    }
    register_clipboard_watch_cold();
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn register_clipboard_watch_cold() {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    crate::overlay::runtime_hooks::shell_presenters::register_clipboard_watch_host(subscribe_boxed);
    CLIPBOARD_WATCH_HOOK.register(subscribe_boxed);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn clipboard_watch_hook_registered() -> bool {
    CLIPBOARD_WATCH_HOOK.get().is_some()
}

/// Subscribes to OS clipboard change notifications.
#[must_use = "dropping the subscription stops watching clipboard changes"]
pub fn on_changed(callback: impl Fn() + Send + Sync + 'static) -> ClipboardSubscription {
    #[cfg(not(target_arch = "wasm32"))]
    register_clipboard_watch();
    super::register_clipboard();
    super::ensure_host_hooks();
    rune_transfer::clipboard::on_changed(callback)
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
