//! UI-thread-scoped raw native surface and display handle borrows for [`OverlayHandle`].

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use std::sync::Mutex;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use std::thread::ThreadId;

use crate::raw_window_handle::{DisplayHandle, WindowHandle};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::raw_window_handle::{RawDisplayHandle, RawWindowHandle};

use super::OverlayHandle;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::{Backing, OverlayCore, SharedCore};

const NO_NATIVE_SURFACE: &str = "overlay has no native surface";
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
const WRONG_THREAD: &str = "overlay raw handle must be borrowed on the UI thread";

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Clone, Copy)]
struct RawHandleEntry {
    owner_thread: ThreadId,
    display: RawDisplayHandle,
    window: RawWindowHandle,
}

// SAFETY: `RawDisplayHandle` and `RawWindowHandle` are `Copy` descriptors with no `Drop`.
// `RawHandleSlot` only borrows a `WindowHandle<'_>` or `DisplayHandle<'_>` from an entry after
// verifying `std::thread::current().id() == entry.owner_thread`, so the contained raw pointers
// are never observed or dereferenced off the UI thread that owns the native surface.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unsafe_code)]
unsafe impl Send for RawHandleEntry {}

/// Live native `(display, window)` handle snapshot published by [`OverlayCore`] on the UI thread.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[doc(hidden)]
pub struct RawHandleSlot {
    entry: Mutex<Option<RawHandleEntry>>,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl RawHandleSlot {
    /// Publishes `handles` as owned by the calling thread, or clears the slot when `None`.
    ///
    /// # Safety
    ///
    /// When `handles` is `Some((display, window))`, both handles must stay valid on the calling
    /// thread until the caller invokes [`clear`](Self::clear) (or replaces the entry) on that same
    /// thread strictly before destroying or invalidating either handle.
    #[allow(unsafe_code)]
    #[doc(hidden)]
    pub unsafe fn set(&self, handles: Option<(RawDisplayHandle, RawWindowHandle)>) {
        let next = handles.map(|(display, window)| RawHandleEntry {
            owner_thread: std::thread::current().id(),
            display,
            window,
        });
        *crate::sync::lock_unpoisoned(&self.entry) = next;
    }

    /// Clears any published handle snapshot.
    #[doc(hidden)]
    pub fn clear(&self) {
        *crate::sync::lock_unpoisoned(&self.entry) = None;
    }

    fn snapshot_on_owner_thread(&self) -> Result<(RawDisplayHandle, RawWindowHandle), String> {
        let entry = *crate::sync::lock_unpoisoned(&self.entry);
        let Some(entry) = entry else {
            return Err(NO_NATIVE_SURFACE.into());
        };
        if entry.owner_thread != std::thread::current().id() {
            return Err(WRONG_THREAD.into());
        }
        Ok((entry.display, entry.window))
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl SharedCore {
    fn raw_handles_on_ui_thread(&self) -> Result<(RawDisplayHandle, RawWindowHandle), String> {
        if self.is_closed() {
            return Err(NO_NATIVE_SURFACE.into());
        }
        self.raw_handles.snapshot_on_owner_thread()
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
fn window_raw_handles(
    window: &winit::window::Window,
) -> Option<(RawDisplayHandle, RawWindowHandle)> {
    use crate::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
    let display = window.display_handle().ok()?.as_raw();
    let surface = window.window_handle().ok()?.as_raw();
    Some((display, surface))
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl OverlayCore {
    /// Publishes the overlay's current native `(display, window)` handles to
    /// [`SharedCore::raw_handles`], or clears the slot when no live native surface exists.
    #[allow(unsafe_code)]
    #[doc(hidden)]
    pub fn sync_raw_handles(&self) {
        if self.closed || self.shared.is_closed() {
            self.shared.raw_handles.clear();
            return;
        }
        let handles = self.current_raw_handles();
        // SAFETY: `OverlayCore` is `!Send` and lives solely on the event-loop thread. Every path
        // that drops or invalidates the backing surface, macOS panel, or Windows CPU window
        // (`hide`, `layer_closed`, `layer_output_gone`, `release`, `release_cpu`,
        // `release_wayland_surface`, and `Drop` via `release`) calls `clear_raw_handles` on this
        // same thread strictly before the native handle is destroyed.
        unsafe { self.shared.raw_handles.set(handles) };
    }

    /// Clears any published native handle snapshot before destroying or invalidating the overlay's
    /// backing surface.
    #[doc(hidden)]
    pub fn clear_raw_handles(&self) {
        self.shared.raw_handles.clear();
    }

    fn current_raw_handles(&self) -> Option<(RawDisplayHandle, RawWindowHandle)> {
        #[cfg(target_os = "windows")]
        if let Some(cpu) = &self.cpu {
            return window_raw_handles(&cpu.window);
        }
        match self.surface.backing()? {
            Backing::Window(window) => {
                #[cfg(target_os = "macos")]
                if let Some(panel) = &self.panel {
                    return Some(panel.raw_handles());
                }
                window_raw_handles(window)
            }
            #[cfg(all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            ))]
            Backing::Layer(layer) => layer.is_live().then(|| layer.raw_handles()),
            #[cfg(all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android")),
                feature = "x11"
            ))]
            Backing::Xwayland(surface) => surface.raw_handles(),
        }
    }
}

impl<T: 'static> OverlayHandle<T> {
    /// Borrow the overlay's raw native surface handle on the UI thread while it is alive.
    ///
    /// On Wayland this yields `RawWindowHandle::Wayland` naming the overlay's `wl_surface` (for
    /// layer-shell, session-lock, and toplevel-fallback overlays), or `RawWindowHandle::Xcb` for
    /// an XWayland fallback. On macOS it yields the adopted `NSView` inside the overlay's panel;
    /// on X11 and Windows it yields the overlay's native window handle.
    ///
    /// Do not retain an extracted pointer beyond the callback. The underlying native surface is
    /// destroyed and replaced on the next show whenever:
    /// - a Wayland overlay (layer-shell, XWayland fallback, or toplevel fallback) is hidden,
    ///   closed by the compositor, or loses its output;
    /// - a macOS or Windows overlay releases its GPU while hidden (`release_gpu_when_hidden` or
    ///   `release_gpu_after`); on X11 the native window stays parked across GPU release;
    /// - a GPU surface configuration is refused and the overlay releases its surface; or
    /// - the overlay is closed or the event loop exits.
    ///
    /// Returns `Err` when called off the UI thread, before the first native surface is ready
    /// (including while a Wayland layer surface awaits its initial configure), while hidden if
    /// hiding destroyed the surface, after [`close`](Self::close), on headless runs, and on web,
    /// iOS, and Android.
    ///
    /// Nesting this call with [`with_raw_display_handle`](Self::with_raw_display_handle) on the
    /// same handle is safe and does not deadlock.
    #[allow(unsafe_code)]
    pub fn with_raw_handle<R>(
        &self,
        f: impl for<'a> FnOnce(WindowHandle<'a>) -> R,
    ) -> Result<R, String> {
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            let _ = f;
            Err(NO_NATIVE_SURFACE.into())
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            let (_, raw) = self.shared.core.raw_handles_on_ui_thread()?;
            // SAFETY: `raw_handles_on_ui_thread` verified that this call runs on the UI thread
            // owning the live native surface, and `OverlayCore` clears the slot before destroying
            // that surface on the same thread. `OverlayHandle` methods (`hide`, `close`) only
            // queue work for a later event-loop turn, so the surface stays valid throughout `f`.
            let handle = unsafe { WindowHandle::borrow_raw(raw) };
            Ok(f(handle))
        }
    }

    /// Borrow the raw native display handle that the overlay's surface lives on, on the UI thread.
    ///
    /// For Wayland layer-shell (and session-lock or toplevel-fallback), X11, macOS, and Windows
    /// overlays, the borrowed [`DisplayHandle`](crate::raw_window_handle::DisplayHandle) names the
    /// event loop's shared native display connection (`wl_display` on Wayland, including in
    /// `.windowless()` apps that show only overlays), so protocol objects or event queues bound on
    /// it can reference the surface from [`with_raw_handle`](Self::with_raw_handle). That shared
    /// display connection stays alive only while the event loop runs, not after
    /// [`App::run`](crate::App::run) or [`App::try_run`](crate::App::try_run) returns; register
    /// [`App::on_display_close`](crate::App::on_display_close) to destroy foreign proxies or
    /// queues before the event loop drops surfaces and closes the display.
    ///
    /// For an XWayland fallback overlay, the returned XCB connection belongs to that overlay
    /// surface alone and is closed when the overlay hides or closes.
    ///
    /// Returns `Err` in the same cases as [`with_raw_handle`](Self::with_raw_handle): off the UI
    /// thread, while the overlay has no live native surface, after [`close`](Self::close), on
    /// headless runs, and on web, iOS, and Android.
    #[allow(unsafe_code)]
    pub fn with_raw_display_handle<R>(
        &self,
        f: impl for<'a> FnOnce(DisplayHandle<'a>) -> R,
    ) -> Result<R, String> {
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            let _ = f;
            Err(NO_NATIVE_SURFACE.into())
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            let (raw, _) = self.shared.core.raw_handles_on_ui_thread()?;
            // SAFETY: `raw_handles_on_ui_thread` verified that this call runs on the UI thread
            // owning the live native surface and its display connection, and `OverlayCore` clears
            // the slot before destroying the surface (and before the event loop closes the
            // display) on the same thread. `OverlayHandle` methods only queue work for a later
            // event-loop turn, so the display stays valid throughout `f`.
            let handle = unsafe { DisplayHandle::borrow_raw(raw) };
            Ok(f(handle))
        }
    }
}
