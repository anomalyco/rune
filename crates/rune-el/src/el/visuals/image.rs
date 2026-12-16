//! Content builders: pixels, image filter, native surfaces and video.

use super::*;

impl El {
    /// Shows `pixels`, scaled into the element's rect and clipped to its corner radius. The image
    /// can change without the view re-running: the next frame draws its latest contents.
    /// An element that sets only its width (`w`, `w_full`) or only its height takes the other
    /// side from the image's aspect ratio, updating when the image decodes or changes shape;
    /// [`aspect_ratio`](Self::aspect_ratio) overrides it.
    pub fn pixels(mut self, pixels: &crate::pixels::Pixels) -> Self {
        rune_core::render_used::mark_block_image(); let cold = self.vis.cold_mut();
        cold.pixels = Some(pixels.clone());
        cold.pixels_fit = None;
        cold.pixels_wrap = None;
        cold.web_image = None;
        self
    }

    /// Shows `pixels` at its own aspect ratio, centred: `Fit` letterboxes the whole image inside
    /// the rect (the corner radius rounds the image), `Fill` covers the rect and crops the overflow.
    ///
    /// Use [`SurfaceFit::source_point`](crate::SurfaceFit::source_point) (or
    /// [`source_point_scaled`](crate::SurfaceFit::source_point_scaled) for logical points at
    /// `Env::scale`, and the `_clamped` variants for drags) with [`SurfacePlace`](crate::SurfacePlace)
    /// to map element-local pointer coordinates back to source pixels with the same snapping.
    pub fn pixels_fit(mut self, pixels: &crate::pixels::Pixels, fit: crate::SurfaceFit) -> Self {
        rune_core::render_used::mark_block_image(); let cold = self.vis.cold_mut();
        cold.pixels = Some(pixels.clone());
        cold.pixels_fit = Some(fit);
        cold.pixels_wrap = None;
        cold.web_image = None;
        self
    }

    /// Places `pixels` at `rect` (`[x, y, w, h]` in points from the element's top-left, allowed
    /// to reach outside the element) and fills the rest of the element by `wrap`:
    /// [`PixelsWrap::Repeat`](crate::PixelsWrap::Repeat) tiles copies side by side,
    /// [`PixelsWrap::Mirror`](crate::PixelsWrap::Mirror) reflects alternating tiles across each
    /// edge, and [`PixelsWrap::Extend`](crate::PixelsWrap::Extend) extends the outermost edge
    /// texels to the element's bounds.
    ///
    /// Matches Skia `SkTileMode::{kRepeat, kMirror, kClamp}` and wgpu
    /// `AddressMode::{Repeat, MirrorRepeat, ClampToEdge}`. Clipped to the element's corner
    /// radius and combines with [`Self::pixels_tint`] and [`Self::image_filter`]. Unlike
    /// [`Self::pixels`], a wrapped image does not supply an intrinsic aspect ratio during layout.
    /// A zero, negative, or non-finite width or height in `rect` draws nothing.
    ///
    /// ```
    /// use rune::{Pixels, PixelsWrap, el};
    ///
    /// let photo = Pixels::new();
    /// let backdrop = el()
    ///     .size(320.0, 180.0)
    ///     .pixels_wrap(&photo, [80.0, 10.0, 160.0, 160.0], PixelsWrap::Mirror);
    /// # let _ = backdrop;
    /// ```
    pub fn pixels_wrap(
        mut self,
        pixels: &crate::pixels::Pixels,
        rect: [f32; 4],
        wrap: crate::PixelsWrap,
    ) -> Self {
        rune_core::render_used::mark_block_image(); let cold = self.vis.cold_mut();
        cold.pixels = Some(pixels.clone());
        cold.pixels_fit = None;
        cold.pixels_wrap = Some((rect, wrap));
        cold.web_image = None;
        self
    }

    /// Repeats `pixels` across the element from its top-left at `tile` (`[w, h]` points per
    /// copy), clipping edge tiles to the element's bounds and corner radius.
    ///
    /// Equivalent to `self.pixels_wrap(pixels, [0.0, 0.0, tile[0], tile[1]], PixelsWrap::Repeat)`.
    /// Matches CSS `background-repeat: repeat; background-size: <w> <h>; background-position: 0 0`.
    /// Combines with [`Self::pixels_tint`] and [`Self::image_filter`], and does not supply an
    /// intrinsic aspect ratio during layout.
    ///
    /// ```
    /// use rune::{Pixels, el};
    ///
    /// let motif = Pixels::new();
    /// let panel = el().size(240.0, 120.0).pixels_tile(&motif, [44.0, 92.0]);
    /// # let _ = panel;
    /// ```
    pub fn pixels_tile(self, pixels: &crate::pixels::Pixels, tile: [f32; 2]) -> Self {
        self.pixels_wrap(pixels, [0.0, 0.0, tile[0], tile[1]], crate::PixelsWrap::Repeat)
    }

    /// Draws this element's [`Self::pixels`] / [`Self::pixels_fit`] / [`Self::pixels_wrap`] /
    /// [`Self::pixels_tile`] image as an alpha mask tinted in `color`, ignoring the image's own
    /// RGB channels and multiplying `color.a` with the image's alpha (and the element's opacity
    /// and corner-radius coverage).
    ///
    /// Matches CSS `mask-image` + `background-color`, SwiftUI `.renderingMode(.template)`,
    /// AppKit `NSImage.isTemplate`, GTK symbolic icons, and [`Self::icon_one_color`] for icons
    /// or sprite overlays loaded at run time. `Color::TRANSPARENT` draws nothing.
    ///
    /// ```
    /// use rune::{Color, Pixels, SurfaceFit, el};
    ///
    /// let icon = Pixels::new();
    /// let tinted = el()
    ///     .size(24.0, 24.0)
    ///     .pixels_fit(&icon, SurfaceFit::Fit)
    ///     .pixels_tint(Color::WHITE.alpha(0.6));
    /// # let _ = tinted;
    /// ```
    pub fn pixels_tint(mut self, color: Color) -> Self {
        self.vis.cold_mut().pixels_tint = Some(color);
        self
    }

    /// Chooses how this element's [`Self::pixels`] / [`Self::pixels_fit`] / [`Self::pixels_wrap`] /
    /// [`Self::pixels_tile`] / [`Self::native_surface`] / [`Self::video`] / [`Self::web_image`] is sampled when scaled: [`ImageFilter::Linear`](crate::ImageFilter::Linear) (default, bilinear with
    /// prefiltered mips) or [`ImageFilter::Nearest`](crate::ImageFilter::Nearest)
    /// (nearest-neighbour from mip level 0, matching CSS `image-rendering: pixelated` and
    /// `wgpu::FilterMode::Nearest`).
    ///
    /// ```
    /// use rune::{ImageFilter, Pixels, el};
    ///
    /// let sprite = Pixels::new();
    /// let crisp = el().size(64.0, 64.0).pixels(&sprite).image_filter(ImageFilter::Nearest);
    /// # let _ = crisp;
    /// ```
    pub fn image_filter(mut self, filter: crate::ImageFilter) -> Self {
        if filter != crate::ImageFilter::Linear || self.vis.cold.image_filter != crate::ImageFilter::Linear {
            self.vis.cold_mut().image_filter = filter;
        }
        self
    }

    /// Paint the newest video frame inside this node. Node dimensions are in points.
    ///
    /// Frames pushed with an [`Orient`](crate::native_surface::Orient) are rotated or flipped while
    /// sampling without rotating this element's layout or hit-testing box; `fit`,
    /// [`surface_anchor`](Self::surface_anchor), and [`surface_unscaled`](Self::surface_unscaled)
    /// place [`Orient::upright`](crate::native_surface::Orient::upright) inside the node, so size
    /// the element to the upright dimensions (swapped for quarter turns) to avoid bars or cropping.
    #[cfg(feature = "media")]
    pub fn native_surface(
        self,
        surface: &(impl rune_core::hosted_surface::AsHostedSurface + ?Sized),
        fit: crate::SurfaceFit,
    ) -> Self {
        self.native_surface_inner(surface.to_hosted_surface(), fit)
    }

    #[cfg(feature = "media")]
    fn native_surface_inner(
        mut self,
        surface: rune_core::hosted_surface::HostedSurface,
        fit: crate::SurfaceFit,
    ) -> Self {
        crate::el::used::mark_video();
        self.vis.cold_mut().surface = Some((surface, fit));
        self
    }

    /// Which edges a surface or [`pixels_fit`](Self::pixels_fit) image sticks to inside this
    /// node, as (horizontal, vertical): `Start` is left and top, `End` is right and bottom. It
    /// positions the spare space `Fit` leaves and the overflow `Fill` crops; the default is
    /// `Center` on both axes. Applies to [`native_surface`](Self::native_surface),
    /// [`video`](Self::video) and `pixels_fit`.
    ///
    /// ```
    /// # use rune::{Align, Pixels, SurfaceFit, el};
    /// # let photo = Pixels::new();
    /// // A cropped image that keeps its top-left corner while the panel is resized.
    /// let view = el().pixels_fit(&photo, SurfaceFit::Fill).surface_anchor(Align::Start, Align::Start);
    /// ```
    pub fn surface_anchor(mut self, horizontal: Align, vertical: Align) -> Self {
        self.vis.cold_mut().surface_place.anchor = [horizontal, vertical];
        self
    }

    /// Draw a surface or `pixels_fit` image at one texel per device pixel instead of scaling it
    /// to the node, so `SurfaceFit` no longer applies. A node bigger than the image leaves the
    /// rest empty; a smaller one crops it. Combine with
    /// [`surface_anchor`](Self::surface_anchor) to choose which edges stay put. It suits a
    /// stream rendered at the window's scale, whose last frame should hold still, not stretch,
    /// until the next one arrives at the node's new size.
    ///
    /// ```
    /// # use rune::{Align, Pixels, SurfaceFit, el};
    /// # let photo = Pixels::new();
    /// let view = el()
    ///     .pixels_fit(&photo, SurfaceFit::Fill)
    ///     .surface_anchor(Align::Start, Align::Start)
    ///     .surface_unscaled(true);
    /// ```
    pub fn surface_unscaled(mut self, unscaled: bool) -> Self {
        self.vis.cold_mut().surface_place.unscaled = unscaled;
        self
    }

    /// Play `video` inside this node: `Fit` letterboxes, `Fill` crops. Frames come from the
    /// display link while it plays; a paused video draws no frames of its own. Audio players
    /// need no element.
    #[cfg(feature = "media")]
    pub fn video(
        self,
        video: &(impl rune_core::hosted_surface::AsHostedVideo + ?Sized),
        fit: crate::SurfaceFit,
    ) -> Self {
        self.native_surface_inner(video.to_hosted_video_surface(), fit)
    }
}
