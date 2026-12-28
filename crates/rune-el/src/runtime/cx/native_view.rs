//! Runtime-queried native-view under-hosting capability ([`Cx::native_view_under_supported`]).

use super::Cx;

impl<S> Cx<S> {
    /// Whether the active window surface and display backend can currently host a
    /// [`NativeView`](crate::NativeView) beneath Rune's canvas via
    /// [`El::native_view_under`](crate::El::native_view_under).
    ///
    /// Unlike the compile-time [`NativeView::under_supported`](crate::NativeView::under_supported)
    /// check (which remains `false` on Linux because support depends on the active display
    /// backend), this reflects the live window:
    ///
    /// - **Linux / desktop Unix:** `true` on a Wayland `xdg_toplevel` when the compositor
    ///   advertises `wl_subcompositor` and the surface supports translucent alpha; `false` on X11,
    ///   layer-shell overlays, and opaque-only surfaces.
    /// - **macOS, Windows, and web:** `true` when the active surface can composite beneath Rune's
    ///   canvas (for example, DirectComposition on Windows and premultiplied-alpha WebGPU or
    ///   transparent canvases on web).
    /// - **Headless runs:** defaults to `false`; override with
    ///   [`Runtime::set_native_view_under_supported`](crate::Runtime::set_native_view_under_supported).
    ///
    /// Memo-tracked: views and `memo` closures rebuild automatically when the capability changes
    /// at runtime (such as after a CPU-to-GPU handover).
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el, text};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     el().child(text(if cx.native_view_under_supported() { "under" } else { "above" }))
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 80.0), Env::default());
    /// rt.set_native_view_under_supported(true);
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn native_view_under_supported(&self) -> bool {
        self.core.native_view_under_supported()
    }
}
