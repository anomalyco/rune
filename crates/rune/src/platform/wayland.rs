pub(crate) mod activation;
pub(crate) mod appmenu;
pub(crate) mod backdrop;
pub(crate) mod drag_source;
pub(crate) mod drop;
pub(crate) mod flash;
#[cfg(any(test, all(feature = "native-file-dialog", target_os = "linux")))]
pub(crate) mod foreign;
#[cfg(test)]
mod axis_value120_tests;

pub(crate) mod output;
pub(crate) use rune_transfer::pipe;
#[allow(unused_imports)]
pub(crate) use rune_transfer::pipe_write;
pub(crate) mod pointer;
/// `OnceLock` event hooks decoupling Wayland host event dispatch from `crate::popup::wayland`
/// (and the future `rune-shell` crate).
///
/// `popup::wayland::wire` populates [`EventHooks`] via [`register_bootstrap`] (or the temporary
/// `desktop-shell` fallback below while `runtime/host_hooks_bootstrap.rs` and `lib.rs` remain
/// outside this prep slice). When `desktop-shell` is disabled or unhooked, both entrypoints are
/// zero-cost no-ops so out-of-fence callers in `window/` and `overlay/` remain unchanged.
#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
pub(crate) mod popup {
    #[cfg(feature = "desktop-shell")]
    use std::sync::OnceLock;

    /// Host-side Wayland popup lifecycle callbacks supplied by `crate::popup::wayland::wire`.
    #[cfg(feature = "desktop-shell")]
    pub(crate) struct EventHooks {
        pub(crate) register_display_thread: fn(usize),
        pub(crate) consumes_parent_window_event:
            fn(&winit::window::Window, &winit::event::WindowEvent) -> bool,
    }

    #[cfg(feature = "desktop-shell")]
    static HOOKS: OnceLock<EventHooks> = OnceLock::new();

    #[cfg(feature = "desktop-shell")]
    static BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

    /// Registers the lazy Wayland popup bootstrap callback. The first registration wins.
    #[cfg(feature = "desktop-shell")]
    #[allow(dead_code)]
    pub(crate) fn register_bootstrap(boot: fn()) {
        BOOTSTRAP.get_or_init(|| boot);
    }

    /// Registers the Wayland popup event callback table. The first registration wins.
    #[cfg(feature = "desktop-shell")]
    pub(crate) fn register_event_hooks(hooks: EventHooks) {
        HOOKS.get_or_init(|| hooks);
    }

    #[cfg(feature = "desktop-shell")]
    #[inline(always)]
    fn get() -> Option<&'static EventHooks> {
        if let Some(hooks) = HOOKS.get() {
            return Some(hooks);
        }
        register_default()
    }

    #[cfg(feature = "desktop-shell")]
    #[cold]
    #[inline(never)]
    fn register_default() -> Option<&'static EventHooks> {
        if let Some(boot) = BOOTSTRAP.get() {
            boot();
        } else {
            // Temporary fallback while `runtime/host_hooks_bootstrap.rs` and `lib.rs` stay outside
            // this prep slice; remove once the facade registers
            // `popup::wayland::wire::ensure_event_hooks`.
            crate::popup::wayland::wire::ensure_event_hooks();
        }
        HOOKS.get()
    }

    #[allow(dead_code)]
    pub(crate) mod wire {
        #[inline(always)]
        pub(crate) fn register_display_thread(display_ptr: usize) {
            #[cfg(feature = "desktop-shell")]
            if let Some(hooks) = super::get() {
                (hooks.register_display_thread)(display_ptr);
            }
            #[cfg(not(feature = "desktop-shell"))]
            let _ = display_ptr;
        }

        #[inline(always)]
        pub(crate) fn consumes_parent_window_event(
            window: &winit::window::Window,
            event: &winit::event::WindowEvent,
        ) -> bool {
            #[cfg(feature = "desktop-shell")]
            if let Some(hooks) = super::get() {
                return (hooks.consumes_parent_window_event)(window, event);
            }
            #[cfg(not(feature = "desktop-shell"))]
            let _ = (window, event);
            false
        }

        #[cfg(not(feature = "desktop-shell"))]
        #[inline(always)]
        pub(crate) fn mark_display_dead(_display_ptr: usize) {}

        #[cfg(not(feature = "desktop-shell"))]
        #[inline(always)]
        pub(crate) fn shutdown() {}
    }
}
pub(crate) mod presentation;
pub(crate) mod primary_selection;
pub(crate) mod serial;
pub(crate) mod teardown;
pub(crate) mod transient;
#[cfg(all(test, unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) mod wire_test_support;

/// Dispatches all already-queued events on `queue` without reading the display socket, ignoring
/// unknown-opcode `BadMessage`s and returning `false` on a backend error.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) use rune_transfer::pipe::drain_queue;

/// True when `conn`'s backend has already recorded a fatal Wayland protocol or socket I/O error
/// (anything other than `WouldBlock`). Reads only the Rust backend mutex and never calls into
/// `libwayland-client`, so it is safe to call even after winit has closed the foreign `wl_display`.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) fn foreign_connection_is_dead(conn: &rune_wayland::Connection) -> bool {
    match conn.backend().last_error() {
        Some(rune_wayland::backend::WaylandError::Protocol(_)) => true,
        Some(rune_wayland::backend::WaylandError::Io(err)) => {
            err.kind() != std::io::ErrorKind::WouldBlock
        }
        None => false,
    }
}

/// Retains one `Arc` handle to a dead foreign `Connection`'s backend so `wayland-backend`'s
/// `ConnectionState::drop` never invokes `wl_proxy_destroy` or `wl_event_queue_destroy` against a
/// `wl_display` that winit may have already freed.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) fn forget_foreign_connection(conn: &rune_wayland::Connection) {
    std::mem::forget(conn.clone());
}
