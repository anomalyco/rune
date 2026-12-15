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

/// Event-loop subsystem owning the shared [`ClipboardSubscription`] for live hosts that registered
/// [`App::on_clipboard_change`](crate::App::on_clipboard_change).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
pub(crate) struct ClipboardWatch {
    /// Type-erased `ClipboardSubscription` so dropping an unused `ClipboardWatch` in binaries
    /// without clipboard watchers never roots `ClipboardSubscription::drop` in `rune-transfer`.
    subscription: Option<Box<dyn std::any::Any + Send>>,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl ClipboardWatch {
    /// Starts watching once any live host registers `App::on_clipboard_change`, or drops the
    /// subscription once none remains.
    pub(crate) fn sync(
        &mut self,
        hosts: &[Option<Box<dyn crate::window::AnyHost>>],
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) {
        let Some(&subscribe) = CLIPBOARD_WATCH_HOOK.get() else {
            return;
        };
        let needed = hosts
            .iter()
            .flatten()
            .any(|h| !h.finished() && h.has_clipboard_change_hook());
        if !needed {
            self.shutdown();
            return;
        }
        if self.subscription.is_some() {
            return;
        }
        let wake_proxy = proxy.clone();
        self.subscription = Some(subscribe(Box::new(move || {
            wake_proxy
                .send_event(crate::window::WakeEvent::ClipboardChange)
                .ok();
        })));
    }

    /// Stops watching before the event loop closes.
    pub(crate) fn shutdown(&mut self) {
        self.subscription = None;
    }
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
