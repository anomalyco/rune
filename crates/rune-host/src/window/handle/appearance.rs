//! Runtime window appearance setters on [`WindowHandle`] (color scheme, system backdrop, and
//! surface transparency).

use std::sync::atomic::Ordering;

use super::{NativeWindow, WindowHandle};
use crate::window::WakeEvent;
use crate::window::opacity::{OpacityRequest, clamp_opacity, decode_opacity_xor, encode_opacity_xor};

/// Reads the current clamped opacity published on `native` (defaults to `1.0`).
#[inline]
#[doc(hidden)] pub fn load_opacity(native: &NativeWindow) -> f32 {
    decode_opacity_xor(native.opacity_xor.load(Ordering::Acquire))
}

/// Whether the native window should accept pointer hit-testing given `click_through`,
/// `concealed`, and current `opacity` (exact `0.0` passes pointer input through).
#[inline]
#[doc(hidden)] pub fn accepts_pointer_hittest_for(click_through: bool, concealed: bool, opacity: f32) -> bool {
    super::accepts_pointer_hittest(click_through, concealed) && opacity > 0.0
}

impl WindowHandle {
    /// Whether this window should currently accept pointer hit-testing for `click_through`,
    /// combining the live concealed flag and published opacity.
    #[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub fn accepts_pointer_hittest_now(&self, click_through: bool) -> bool {
        accepts_pointer_hittest_for(
            click_through,
            self.native.concealed.load(Ordering::Acquire),
            load_opacity(&self.native),
        )
    }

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

    /// Sets whole-window opacity (`0.0..=1.0`) from outside a handler, retained across recreation.
    /// `None` (or `Spring::NONE` / Reduce Motion) snaps at once; `Some(spring)` animates on the
    /// display clock. Clamps non-finite/`< 0.0`/`> 1.0` into `[0.0, 1.0]` (`NaN` -> `1.0`), clears
    /// any [`Self::bind_opacity`], and passes pointer hits through at `0.0` (respecting
    /// [`Self::set_click_through`]). Applied on macOS (`NSWindow.alphaValue`), Windows
    /// (`SetLayeredWindowAttributes`), and `--desktop`; ignored elsewhere. Thread-safe.
    pub fn set_opacity(&self, opacity: f32, spring: Option<crate::Spring>) {
        if self.is_closed() { return; }
        let request = OpacityRequest::new(opacity, spring);
        if request.spring.is_none() { self.set_opacity_state(request.target); }
        self.send(move |slot| WakeEvent::Opacity(slot, request));
    }

    /// Binds whole-window opacity (`0.0..=1.0`) to a live value (`&Live<f32>` or
    /// [`crate::live::Binding<f32>`]), stepped each display frame without rebuilding the view.
    /// Clamps into `[0.0, 1.0]` (`NaN` -> `1.0`); snaps under Reduce Motion. Replaced by another
    /// `bind_opacity` or cleared by [`Self::set_opacity`] / [`Tx::set_window_opacity`](crate::Tx::set_window_opacity).
    pub fn bind_opacity(&self, value: impl Into<crate::live::Binding<f32>>) {
        if self.is_closed() { return; }
        let bound = crate::live::Bound::new(value, crate::live::Property::Opacity);
        if let Some(initial) = bound.peek_f32() { self.set_opacity_state(clamp_opacity(initial)); }
        self.send(move |slot| WakeEvent::BindOpacity(slot, Box::new(bound)));
    }

    /// Current clamped window opacity in `0.0..=1.0` (default `1.0`); independent of
    /// [`Self::set_concealed`], which restores this value on reveal.
    pub fn opacity(&self) -> f32 { load_opacity(&self.native) }

    #[doc(hidden)] pub fn set_opacity_state(&self, opacity: f32) {
        self.native.opacity_xor.store(encode_opacity_xor(opacity), Ordering::Release);
    }

    /// Updates per-screen mobile system chrome preferences (supported orientations, status bar
    /// visibility and style, home indicator auto-hide, and deferred screen-edge system gestures).
    ///
    /// Safe to call from any thread; requests made before the window starts apply once it does.
    /// Applied natively on iOS (`UIViewController`); tracked as a zero-overhead no-op on desktop
    /// and web. Read the latest requested preferences immediately with [`Self::system_chrome`].
    pub fn set_system_chrome(&self, chrome: crate::SystemChrome) {
        if self.is_closed() { return; }
        self.set_system_chrome_state(chrome);
        self.send(move |slot| WakeEvent::SystemChrome(slot, chrome));
    }

    /// Current mobile system chrome preferences requested for this window
    /// ([`App::system_chrome`](crate::App::system_chrome), [`Self::set_system_chrome`], or
    /// [`crate::Tx::set_system_chrome`]).
    pub fn system_chrome(&self) -> crate::SystemChrome {
        crate::SystemChrome::from_packed_u16(self.native.system_chrome.load(Ordering::Acquire))
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn seed_system_chrome(&self, chrome: crate::SystemChrome) {
        let encoded = 0x8000 | chrome.to_packed_u16();
        _ = self.native.system_chrome.compare_exchange(0, encoded, Ordering::AcqRel, Ordering::Acquire);
    }

    #[doc(hidden)] pub fn set_system_chrome_state(&self, chrome: crate::SystemChrome) {
        self.native.system_chrome.store(0x8000 | chrome.to_packed_u16(), Ordering::Release);
    }

    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn reapply_win32_opacity(&self, window: &winit::window::Window) {
        let opacity = self.opacity();
        let was = self.native.opacity_layered.load(Ordering::Acquire);
        if opacity >= 1.0 && !was { return; }
        let keep = self.native.click_through.load(Ordering::Acquire) || self.native.concealed.load(Ordering::Acquire) || opacity <= 0.0;
        let next = crate::platform::win32::opacity::apply_window_opacity(window, opacity, was, keep);
        self.native.opacity_layered.store(next, Ordering::Release);
    }
}
