//! Runtime window appearance setters on [`WindowHandle`] (color scheme, system backdrop, and
//! surface transparency).

use super::WindowHandle;
#[cfg(not(target_arch = "wasm32"))]
use crate::window::WakeEvent;

impl WindowHandle {
    /// Overrides this window's native light or dark chrome at runtime, retained across native
    /// recreation.
    ///
    /// On Windows this updates the native titlebar (`DWMWA_USE_IMMERSIVE_DARK_MODE`), on macOS
    /// `NSWindow.appearance` (and `NSPanel.appearance` for non-activating panels), on Wayland
    /// client-side decorations, and on X11 `_GTK_THEME_VARIANT`. Passing
    /// [`ColorScheme::System`](crate::ColorScheme::System) clears the per-window override so the
    /// window inherits any app-wide override from
    /// [`AppHandle::set_color_scheme`](crate::AppHandle::set_color_scheme) or the operating
    /// system's appearance.
    ///
    /// Safe to call from any thread; requests made before the window starts apply once it does.
    /// Ignored on web and headless.
    ///
    /// ```no_run
    /// use rune::{AppSpec, ColorScheme, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("notes", AppSpec::new("Notes", (480.0, 360.0), || (), |_, _| el()))
    ///     .on_created(|handle| handle.set_color_scheme(ColorScheme::Dark));
    /// let _ = spec;
    /// ```
    pub fn set_color_scheme(&self, scheme: crate::ColorScheme) {
        #[cfg(not(target_arch = "wasm32"))]
        self.send(move |slot| WakeEvent::ColorScheme(slot, scheme));
        #[cfg(target_arch = "wasm32")]
        let _ = scheme;
    }

    /// Requests a whole-window system backdrop material ([`WindowBackdrop`](crate::WindowBackdrop))
    /// at runtime, retained across native window recreation.
    ///
    /// When a non-[`None`](crate::WindowBackdrop::None) backdrop is supported by the operating
    /// system or compositor and the window is currently opaque, Rune automatically switches the
    /// window to transparent (reconfiguring in place on Wayland, or recreating the cloaked native
    /// window under this same handle on Windows while preserving placement, maximized state,
    /// focus, and in-view keyboard focus). Calling this with an unsupported backdrop on an opaque
    /// window is a no-op. Passing [`WindowBackdrop::None`](crate::WindowBackdrop::None) clears the
    /// backdrop without switching a transparent window back to opaque; call
    /// [`Self::set_transparent`] with `false` to return to an opaque window and re-enable
    /// `ResizeSync`.
    ///
    /// Reports what the OS actually activated through
    /// [`Cx::window_backdrop`](crate::Cx::window_backdrop) (Windows draws the live material only
    /// while the window is the foreground window and shows a flat fallback while unfocused). Safe
    /// to call from any thread; requests made before the window starts apply once it does. Ignored
    /// on web and headless.
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowBackdrop, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("notes", AppSpec::new("Notes", (480.0, 360.0), || (), |_, _| el()))
    ///     .on_created(|handle| handle.set_window_backdrop(WindowBackdrop::Mica));
    /// let _ = spec;
    /// ```
    pub fn set_window_backdrop(&self, backdrop: crate::WindowBackdrop) {
        #[cfg(not(target_arch = "wasm32"))]
        self.send(move |slot| WakeEvent::WindowBackdrop(slot, backdrop));
        #[cfg(target_arch = "wasm32")]
        let _ = backdrop;
    }

    /// Switches this window's surface transparency at runtime
    /// ([`WindowOptions::transparent`](crate::WindowOptions::transparent)), retained across native
    /// window recreation.
    ///
    /// A no-op when the window is already in the requested transparency state. On macOS and Linux
    /// Wayland GPU windows, the native window and swapchain alpha mode reconfigure in place. On
    /// Windows (`WS_EX_NOREDIRECTIONBITMAP`) and X11 (24-bit vs 32-bit visual depth), Rune
    /// recreates the native window under this same handle—firing `on_window_released` then
    /// `on_window` (never `on_close`), holding the replacement cloaked until its first frame, and
    /// preserving placement, maximized/full-screen state, window focus, and in-view keyboard
    /// focus. Returning a Windows window to opaque (`false`) restores `ResizeSync` eligibility.
    ///
    /// Safe to call from any thread; requests made before the window starts apply once it does.
    /// Ignored on web and headless.
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("notes", AppSpec::new("Notes", (480.0, 360.0), || (), |_, _| el()))
    ///     .on_created(|handle| handle.set_transparent(true));
    /// let _ = spec;
    /// ```
    pub fn set_transparent(&self, transparent: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        self.send(move |slot| WakeEvent::WindowTransparent(slot, transparent));
        #[cfg(target_arch = "wasm32")]
        let _ = transparent;
    }
}
