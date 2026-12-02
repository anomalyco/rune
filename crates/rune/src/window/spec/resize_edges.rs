//! Interior resize-edge policy for Wayland `DecorationMode::Server` windows ([`ResizeEdges`]).

use super::{ConfiguredWindowOptions, MacWindowOptions, WindowOptions, WindowsWindowOptions};

/// Controls whether Rune adds interior pointer resize bands inside a window's edges when the
/// Wayland compositor draws server-side decorations (`DecorationMode::Server`).
///
/// Configure per window with [`App::resize_edges`](crate::App::resize_edges),
/// [`WindowSpec::resize_edges`](crate::WindowSpec::resize_edges), or
/// [`WindowOptions::resize_edges`](crate::WindowOptions::resize_edges). Defaults to
/// [`ResizeEdges::Auto`].
///
/// Interior resize bands are always skipped when the window is full screen, maximized,
/// non-resizable, borderless, or already using Rune's own client-side frame. Unlike Rune's
/// own client-side frame edges, server-decoration resize bands stay outside modal scope so a
/// press near a window edge while a modal is open dismisses the modal instead of resizing.
///
/// Ignored on macOS, Windows, X11, Wayland `DecorationMode::Client`, iOS, Android, and web.
///
/// ```no_run
/// use rune::{App, AppSpec, ResizeEdges, el};
///
/// App::new(AppSpec::new("Editor", (800.0, 600.0), || (), |_, _| el()))
///     .resize_edges(ResizeEdges::Never)
///     .run();
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ResizeEdges {
    /// Framework default: enable interior resize bands (including on tiled sides) on Wayland
    /// `DecorationMode::Server` compositors that draw a frame without exterior grab borders
    /// (currently niri, detected via `NIRI_SOCKET` or `XDG_CURRENT_DESKTOP` containing `niri`),
    /// while leaving compositors with outer grab handles (such as KWin and labwc) untouched so
    /// edge-flush controls and scrollbars keep their hits.
    #[default]
    Auto,
    /// Always add interior resize bands on resizable, non-maximized, non-full-screen Wayland
    /// `DecorationMode::Server` windows, regardless of compositor.
    Always,
    /// Never add Rune's interior resize bands in `DecorationMode::Server`, for apps that draw
    /// their own `.window_resize()` edges.
    Never,
}

impl WindowOptions {
    /// Configures interior resize bands for Wayland `DecorationMode::Server` windows without
    /// adding fields to existing `WindowOptions` struct literals. Ignored on other platforms.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, ResizeEdges, WindowOptions, el};
    ///
    /// let configured = WindowOptions::default().resize_edges(ResizeEdges::Never);
    /// App::new(AppSpec::new("Editor", (800.0, 600.0), || (), |_, _| el()))
    ///     .configured_options(configured)
    ///     .run();
    /// ```
    pub fn resize_edges(self, edges: ResizeEdges) -> ConfiguredWindowOptions {
        ConfiguredWindowOptions {
            options: self,
            native: MacWindowOptions::default(),
            windows: WindowsWindowOptions::default(),
            resize_edges: Some(edges),
            transient: super::TransientSpec::default(),
        }
    }
}

impl ConfiguredWindowOptions {
    /// Sets the interior resize-edge policy for Wayland `DecorationMode::Server` windows,
    /// preserving any preset, `.macos(...)`, or `.windows(...)` settings already configured.
    /// Ignored on other platforms.
    ///
    /// ```no_run
    /// use rune::{MacWindowOptions, ResizeEdges, WindowOptions};
    ///
    /// let opts = WindowOptions::default()
    ///     .macos(MacWindowOptions::default().shadow(true))
    ///     .resize_edges(ResizeEdges::Always);
    /// let _ = opts;
    /// ```
    pub fn resize_edges(mut self, edges: ResizeEdges) -> Self {
        self.resize_edges = Some(edges);
        self
    }
}

impl<S: 'static> crate::App<S> {
    /// Controls whether Rune adds interior pointer resize bands inside this window's edges when
    /// the Wayland compositor draws server-side decorations (`DecorationMode::Server`).
    ///
    /// Defaults to [`ResizeEdges::Auto`], which enables interior resize bands (including on
    /// tiled sides) on niri while leaving KWin and labwc untouched. Pass [`ResizeEdges::Never`]
    /// to opt out when the app draws its own `.window_resize()` bands, or
    /// [`ResizeEdges::Always`] to enable them on every Wayland `DecorationMode::Server`
    /// compositor. Ignored on non-Wayland platforms and in full screen, maximized, or
    /// non-resizable windows.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, ResizeEdges, el};
    ///
    /// App::new(AppSpec::new("Editor", (800.0, 600.0), || (), |_, _| el()))
    ///     .resize_edges(ResizeEdges::Never)
    ///     .run();
    /// ```
    pub fn resize_edges(mut self, edges: ResizeEdges) -> Self {
        self.resize_edges = edges;
        self
    }
}

#[cfg(test)]
#[path = "resize_edges_tests.rs"]
mod tests;
