#[doc(hidden)] pub mod activation;
#[doc(hidden)] pub mod appmenu;
#[doc(hidden)] pub mod backdrop;
#[doc(hidden)] pub mod drag_source;
#[doc(hidden)] pub mod drop;
#[doc(hidden)] pub mod flash;
#[cfg(any(test, feature = "test-hooks", all(feature = "native-file-dialog", target_os = "linux")))]
#[doc(hidden)] pub mod foreign;

#[doc(hidden)] pub mod output;
#[doc(hidden)] pub use rune_transfer::pipe;
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_transfer::pipe_write;
#[doc(hidden)] pub mod pointer;
/// `OnceLock` event hooks decoupling Wayland host event dispatch from `crate::popup::wayland`
/// (and the future `rune-shell` crate).
///
/// `popup::wayland::wire` populates [`EventHooks`] via [`register_bootstrap`] (installed by
/// `runtime/host_hooks_bootstrap.rs`). When `desktop-shell` is disabled or unhooked, both entrypoints are
/// zero-cost no-ops so out-of-fence callers in `window/` and `overlay/` remain unchanged.
#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
#[doc(hidden)] pub mod popup {
    #[cfg(feature = "desktop-shell")]
    use std::sync::OnceLock;

    /// Host-side Wayland popup lifecycle callbacks supplied by `crate::popup::wayland::wire`.
    #[cfg(feature = "desktop-shell")]
    #[doc(hidden)] pub struct EventHooks {
        #[doc(hidden)] pub register_display_thread: fn(usize),
        #[doc(hidden)] pub consumes_parent_window_event:
            fn(&winit::window::Window, &winit::event::WindowEvent) -> bool,
        #[doc(hidden)] pub destroy_for_parent_window: fn(&winit::window::Window),
        #[doc(hidden)] pub destroy_for_parent_surface: fn(usize, u32),
    }

    #[cfg(feature = "desktop-shell")]
    static HOOKS: OnceLock<EventHooks> = OnceLock::new();

    #[cfg(feature = "desktop-shell")]
    static BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

    /// Registers the lazy Wayland popup bootstrap callback. The first registration wins.
    #[cfg(feature = "desktop-shell")]
    #[allow(dead_code)]
    #[doc(hidden)] pub fn register_bootstrap(boot: fn()) {
        BOOTSTRAP.get_or_init(|| boot);
    }

    /// Registers the Wayland popup event callback table. The first registration wins.
    #[cfg(feature = "desktop-shell")]
    #[doc(hidden)] pub fn register_event_hooks(hooks: EventHooks) {
        HOOKS.get_or_init(|| hooks);
    }

    #[cfg(feature = "desktop-shell")]
    #[inline(always)]
    #[doc(hidden)] pub fn get() -> Option<&'static EventHooks> {
        if let Some(hooks) = HOOKS.get() {
            return Some(hooks);
        }
        register_default()
    }

    #[cfg(feature = "desktop-shell")]
    #[cold]
    #[inline(never)]
    fn register_default() -> Option<&'static EventHooks> {
        if BOOTSTRAP.get().is_none() {
            rune_runtime::runtime::host_hooks::ensure_el_hooks();
        }
        if let Some(boot) = BOOTSTRAP.get() {
            boot();
        }
        HOOKS.get()
    }

    #[allow(dead_code)]
    #[doc(hidden)] pub mod wire {
        #[inline(always)]
        #[doc(hidden)] pub fn register_display_thread(display_ptr: usize) {
            #[cfg(feature = "desktop-shell")]
            if let Some(hooks) = super::get() {
                (hooks.register_display_thread)(display_ptr);
            }
            #[cfg(not(feature = "desktop-shell"))]
            let _ = display_ptr;
        }

        #[inline(always)]
        #[doc(hidden)] pub fn consumes_parent_window_event(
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

        #[inline(always)]
        #[doc(hidden)] pub fn destroy_for_parent_window(window: &winit::window::Window) {
            #[cfg(feature = "desktop-shell")]
            if let Some(hooks) = super::HOOKS.get() {
                (hooks.destroy_for_parent_window)(window);
            }
            #[cfg(not(feature = "desktop-shell"))]
            let _ = window;
        }

        #[inline(always)]
        #[doc(hidden)] pub fn destroy_for_parent_surface(display_ptr: usize, surface_id: u32) {
            #[cfg(feature = "desktop-shell")]
            if let Some(hooks) = super::HOOKS.get() {
                (hooks.destroy_for_parent_surface)(display_ptr, surface_id);
            }
            #[cfg(not(feature = "desktop-shell"))]
            let _ = (display_ptr, surface_id);
        }

        #[cfg(not(feature = "desktop-shell"))]
        #[inline(always)]
        #[doc(hidden)] pub fn mark_display_dead(_display_ptr: usize) {}

        #[cfg(not(feature = "desktop-shell"))]
        #[inline(always)]
        #[doc(hidden)] pub fn shutdown() {}
    }
}
#[doc(hidden)] pub mod presentation;
#[doc(hidden)] pub mod primary_selection;
#[doc(hidden)] pub mod serial;
#[doc(hidden)] pub mod teardown;
#[doc(hidden)] pub mod transient;

/// Dispatches all already-queued events on `queue` without reading the display socket, ignoring
/// unknown-opcode `BadMessage`s and returning `false` on a backend error.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub use rune_transfer::pipe::drain_queue;

/// True when `conn`'s backend has already recorded a fatal Wayland protocol or socket I/O error
/// (anything other than `WouldBlock`). Reads only the Rust backend mutex and never calls into
/// `libwayland-client`, so it is safe to call even after winit has closed the foreign `wl_display`.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn foreign_connection_is_dead(conn: &rune_wayland::Connection) -> bool {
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
#[doc(hidden)] pub fn forget_foreign_connection(conn: &rune_wayland::Connection) {
    std::mem::forget(conn.clone());
}
