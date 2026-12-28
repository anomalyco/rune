//! Opt-in first-presentation deferral on [`WindowOptions`].

use super::WindowOptions;

impl WindowOptions {
    /// Creates and configures the native window and initializes its renderer normally, but
    /// withholds its first visible presentation until
    /// [`WindowHandle::release_first_present`](crate::WindowHandle::release_first_present) (or
    /// [`AppHandle::release_first_present`](crate::AppHandle::release_first_present)) is called
    /// (default `false`).
    ///
    /// On Wayland, unlike [`visible(false)`](Self::visible) (which defers native window creation
    /// until the first `show()` or `open()`), this creates the `xdg_toplevel` with its initial
    /// empty commit so `on_created`, renderer setup, geometry updates, application updates, and
    /// offscreen compositor work can run before the first content buffer is attached. Some Wayland
    /// desktop environments may still enumerate an unpresented toplevel; keep `visible(false)` or
    /// [`App::windowless`](crate::App::windowless) when deferred native creation is required.
    ///
    /// On macOS, Windows, and X11, the native window is created hidden and ordered in on release.
    /// While held, desktop CPU-first startup (`CpuFirst::Auto` / `CpuFirst::Gpu`) is bypassed when
    /// a GPU backend is compiled in so the GPU renderer is ready immediately; explicit
    /// `CpuFirst::Only` still opens on the CPU renderer without presenting.
    ///
    /// The hold is one-shot for the initial presentation and does not re-arm after a later hide or
    /// recreate cycle. Ignored on macOS launcher panels, web, iOS, and Android.
    pub fn defer_first_present(mut self, defer: bool) -> Self {
        if defer {
            self.extra_mut().defer_first_present = true;
        } else if let Some(extra) = self.extra.as_mut() {
            extra.defer_first_present = false;
        }
        self
    }

    /// Whether this window defers its first presentation until explicitly released via
    /// [`WindowHandle::release_first_present`](crate::WindowHandle::release_first_present) or
    /// [`AppHandle::release_first_present`](crate::AppHandle::release_first_present).
    pub fn is_first_present_deferred(&self) -> bool {
        self.extra.as_ref().is_some_and(|e| e.defer_first_present)
    }
}
