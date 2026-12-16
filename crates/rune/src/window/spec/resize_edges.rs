//! Interior resize-edge policy for Wayland `DecorationMode::Server` windows ([`ResizeEdges`]).

use super::WindowOptions;

pub use rune_el::runtime_pods::window::ResizeEdges;

impl WindowOptions {
    /// Sets the interior resize-edge policy for Wayland `DecorationMode::Server` windows,
    /// preserving any preset, `.macos(...)`, or `.windows(...)` settings already configured.
    /// Ignored on other platforms.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, ResizeEdges, WindowOptions, el};
    ///
    /// let options = WindowOptions::default()
    ///     .macos(|m| m.shadow(true))
    ///     .resize_edges(ResizeEdges::Never);
    /// App::new(AppSpec::new("Editor", (800.0, 600.0), || (), |_, _| el()))
    ///     .window_options(options)
    ///     .run();
    /// ```
    pub fn resize_edges(mut self, edges: ResizeEdges) -> Self {
        self.extra_mut().resize_edges = Some(edges);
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
