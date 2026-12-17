//! Public [`Runtime<S>`] wrappers for isolated scaled painting and per-frame native view
//! placements, moved out of `runtime/paint/build/scaled.rs` and `runtime/paint/native_view.rs`
//! so `paint` can extract without `E0116` coherence violations.

use super::*;
use crate::native_view::NativeViewDraw;
use crate::runtime::paint::ScaledPaint;

impl<S: 'static> Runtime<S> {
    /// Repaints the entire last-built window UI into an isolated [`ScaledPaint`] at `scale`
    /// device pixels per view point (matching [`Env::new`](crate::Env::new) /
    /// [`Runtime::input_scale`]) without modifying the window's scale, instances, marks, surfaces,
    /// hit regions, `PaintKeep`, or text-quad cache.
    ///
    /// Layout in view points and line breaks stay identical to the live window while boxes,
    /// borders, radii, shadows, vector icons, shapes, grids, and text glyphs are rasterized at
    /// `scale`. Subpixel RGB font smoothing (`ClearType`, `WindfoilRgb`) temporarily uses its
    /// grayscale twin so off-window and tilted 3D-plane textures avoid RGB fringes. When `scale`
    /// equals `self.env.scale` and the live frame already used grayscale glyphs, the live stream
    /// is cloned directly without re-painting.
    ///
    /// Returns `Err` if no frame has been built yet, `scale` is not finite and positive, or the
    /// resulting pixel target is empty or exceeds capture limits.
    pub fn paint_at_scale(&mut self, scale: f32) -> Result<ScaledPaint, String> {
        self.core_mut().paint_at_scale(scale)
    }

    /// Like [`Self::paint_at_scale`], but writes into `out`, reusing its `instances`, `marks`,
    /// and (under `media`) `surfaces` backing buffers across steady-state frames (non-empty
    /// effect vectors still allocate via `split_off` in `subtree.rs`).
    pub fn paint_at_scale_into(
        &mut self,
        scale: f32,
        out: &mut ScaledPaint,
    ) -> Result<(), String> {
        self.core_mut().paint_at_scale_into(scale, out)
    }

    /// Repaints the window-point rectangle `rect` (`[x, y, width, height]`) of the last-built
    /// window UI into an isolated, origin-translated [`ScaledPaint`] at `scale` device pixels per
    /// view point without modifying the window's scale or live-frame state.
    ///
    /// Unlike [`Self::paint_at_scale`], capture size limits are checked against the cropped
    /// region's pixel size (`(rect[2] / self.zoom() * scale, rect[3] / self.zoom() * scale)`)
    /// rather than the full window, allowing high-scale macro shots of small regions of large
    /// windows. Under non-unit UI zoom (`Cx::zoom`), `rect` is converted from window points to
    /// view points (matching [`Runtime::to_window`] and [`Runtime::window_viewport`]). Unlike
    /// [`Self::paint_subtree_at_scale`], ancestor clips, rounded masks, surrounding siblings,
    /// anchored overlays, and backdrop effects are preserved while geometry completely outside
    /// `rect` is culled. The painted stream is translated so `rect`'s top-left sits at `(0, 0)`
    /// within [`ScaledPaint::size`].
    ///
    /// Returns `Err` if no frame has been built yet, `scale` is not finite and positive, `rect`
    /// has non-finite coordinates or non-positive size, or the cropped pixel target is empty or
    /// exceeds capture limits.
    pub fn paint_rect_at_scale(&mut self, rect: [f32; 4], scale: f32) -> Result<ScaledPaint, String> {
        self.core_mut().paint_rect_at_scale(rect, scale)
    }

    /// Like [`Self::paint_rect_at_scale`], but writes into `out`, reusing its `instances`, `marks`,
    /// and (under `media`) `surfaces` backing buffers across steady-state frames (non-empty
    /// effect vectors still allocate via `split_off` in `subtree.rs`).
    pub fn paint_rect_at_scale_into(
        &mut self,
        rect: [f32; 4],
        scale: f32,
        out: &mut ScaledPaint,
    ) -> Result<(), String> {
        self.core_mut().paint_rect_at_scale_into(rect, scale, out)
    }

    /// Repaints the live mounted element subtree named `key` into an isolated, origin-translated
    /// [`ScaledPaint`] at `scale` device pixels per view point without modifying the live frame.
    ///
    /// Only the element named `key` and its descendants are painted, translated so the element's
    /// top-left sits at `(0, 0)` within [`ScaledPaint::size`]. Surrounding siblings, ancestor
    /// clips, and overlays outside the subtree are excluded.
    ///
    /// Returns `Err` if no frame has been built yet, `scale` is not finite and positive, `key` is
    /// not mounted, or the resulting pixel target is empty or exceeds capture limits.
    pub fn paint_subtree_at_scale(&mut self, key: &str, scale: f32) -> Result<ScaledPaint, String> {
        self.core_mut().paint_subtree_at_scale(key, scale)
    }

    /// The visible [`El::native_view`](crate::El::native_view) elements of the last built frame,
    /// in paint order and physical pixels ([`NativeViewDraw`]).
    ///
    /// ```
    /// # use rune::{Env, NativeView, Runtime, el};
    /// let slot = NativeView::new();
    /// let mut rt = Runtime::new(
    ///     slot,
    ///     |s, _| el().child(el().size(120.0, 80.0).radius(10.0).native_view(s)),
    ///     (200.0, 200.0),
    ///     Env::default(),
    /// );
    /// rt.frame(0.0);
    /// let draw = &rt.native_views()[0];
    /// assert_eq!(draw.points(rt.window_scale()), ([0.0, 0.0, 120.0, 80.0], None, 10.0));
    /// ```
    pub fn native_views(&self) -> &[NativeViewDraw] {
        self.core().native_views()
    }
}
