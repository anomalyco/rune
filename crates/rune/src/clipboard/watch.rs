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

/// Subscribes to OS clipboard change notifications.
#[must_use = "dropping the subscription stops watching clipboard changes"]
pub fn on_changed(callback: impl Fn() + Send + Sync + 'static) -> ClipboardSubscription {
    super::register_clipboard();
    super::ensure_host_hooks();
    rune_transfer::clipboard::on_changed(callback)
}

/// Event-loop subsystem owning the shared [`ClipboardSubscription`] for live hosts that registered
/// [`App::on_clipboard_change`](crate::App::on_clipboard_change).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct ClipboardWatch {
    subscription: Option<ClipboardSubscription>,
}

#[cfg(not(target_arch = "wasm32"))]
impl ClipboardWatch {
    /// Starts watching once any live host registers `App::on_clipboard_change`, or drops the
    /// subscription once none remains.
    pub(crate) fn sync(
        &mut self,
        hosts: &[Option<Box<dyn crate::window::AnyHost>>],
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) {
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
        self.subscription = Some(on_changed(move || {
            wake_proxy
                .send_event(crate::window::WakeEvent::ClipboardChange)
                .ok();
        }));
    }

    /// Stops watching before the event loop closes.
    pub(crate) fn shutdown(&mut self) {
        self.subscription = None;
    }
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;
