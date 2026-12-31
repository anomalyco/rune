//! Display-only web images (`El::web_image`, `El::web_image_fit`): an opt-in browser `<img>`
//! layer synchronized with Rune's layout, scroll, animation and clipping on every frame without
//! reading pixels or requiring CORS headers.
//!
//! `ImageCache::url` fetches bytes and decodes pixels so Rune can draw images through the GPU
//! atlas (with full z-layering, shaders, tinting and tiling), which the browser blocks for
//! cross-origin URLs that omit `Access-Control-Allow-Origin`. `El::web_image` lets an app
//! display such URLs through an ordinary `<img>` element without `crossOrigin`: the browser keeps
//! its normal cross-origin restrictions and Rune never accesses the bitmap bytes.
//!
//! Because a DOM element cannot interleave between GPU draw calls inside one `<canvas>`, the
//! web image layer sits above the canvas (and below the accessibility mirror, with
//! `pointer-events: none` so all input reaches Rune normally). It suits avatars, thumbnails,
//! previews and media cards that do not need canvas-drawn popovers or shaders composited over
//! them. On native and headless runs nothing renders the DOM layer, so the element's own fill and
//! border stand in while layout and `Runtime::web_images` stay identical.

use std::rc::Rc;
use std::sync::Arc;

use rune_motion::NodeId;

use crate::el::El;

/// Stored on `VisualCold` for `El::web_image` and `El::web_image_fit`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct WebImage {
    pub url: Arc<str>,
    #[doc(hidden)] pub fit: Option<crate::SurfaceFit>,
}

/// One enclosing rounded clip (`El::clip_rounded` or `El::clip_corners`) applied to a
/// [`WebImageDraw`], in CSS pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WebImageClip {
    /// Clip box `[x, y, width, height]` in CSS pixels.
    pub rect: [f32; 4],
    /// Corner radii `[top_left, top_right, bottom_right, bottom_left]` in CSS pixels.
    pub radii: [f32; 4],
}

/// One visible display-only web image (`El::web_image` or `El::web_image_fit`) built for the
/// current frame, in paint order and CSS pixels.
///
/// Coordinates are in viewport CSS pixels for full-viewport and inline canvases, and in document
/// CSS pixels for `App::web_document`.
#[derive(Clone, Debug, PartialEq)]
pub struct WebImageDraw {
    /// Stable node identity across frames, used by the web bridge to reuse the `<img>` element
    /// without re-requesting or flickering on scroll, resize or animation.
    pub id: NodeId,
    /// Validated image URL (`http:`, `https:`, or a relative path).
    pub url: Arc<str>,
    /// Drawn image box `[x, y, width, height]` in CSS pixels, inset inside any visible border so
    /// a border drawn on the canvas remains visible around the image.
    pub rect: [f32; 4],
    /// Corner radii `[top_left, top_right, bottom_right, bottom_left]` in CSS pixels.
    pub radii: [f32; 4],
    /// Effective rectangular clip `[x, y, width, height]` in CSS pixels when enclosing clips cut
    /// into the image's bounds, or `None` when the image is wholly inside its clip.
    pub clip: Option<[f32; 4]>,
    /// Enclosing rounded clips (`El::clip_rounded`, `El::clip_corners`) whose corner zones
    /// overlap the image, outermost to innermost.
    pub rounded_clips: Vec<WebImageClip>,
    /// Aspect-ratio fit (`None` or `Some(SurfaceFit::Stretch)` maps to `object-fit: fill`,
    /// `Some(SurfaceFit::Fit)` to `contain`, `Some(SurfaceFit::Fill)` to `cover`, and
    /// `Some(SurfaceFit::ScaleDown)` to `scale-down`). Ignored when `unscaled` is true.
    pub fit: Option<crate::SurfaceFit>,
    /// Horizontal and vertical anchor (`El::surface_anchor`, CSS `object-position`).
    pub anchor: [crate::Align; 2],
    /// Draw at intrinsic size without scaling (`El::surface_unscaled`, CSS `object-fit: none`).
    pub unscaled: bool,
    /// Nearest-neighbour sampling (`El::image_filter(ImageFilter::Nearest)`, CSS `pixelated`).
    pub nearest: bool,
    /// Composed opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Composed CSS 2D affine matrix `[a, c, b, d, e, f]` when rotated via `El::rotate`, or
    /// `None` when upright.
    pub transform: Option<[f32; 6]>,
}

impl El {
    /// Displays the raster image at `url` on web using a display-only `<img>` element without
    /// CORS or pixel readback, stretched to fill the element's box (matching [`El::pixels`]).
    ///
    /// Use this opt-in mode when loading cross-origin images whose server omits
    /// `Access-Control-Allow-Origin`: the browser keeps its normal cross-origin restrictions and
    /// Rune never reads the decoded pixels. For same-origin or CORS-enabled images that need GPU
    /// layering under overlays, shaders, tinting or tiling, prefer [`ImageCache::url`](crate::ImageCache::url)
    /// with [`El::pixels`].
    ///
    /// Combines with [`El::radius`], [`El::corners`], [`El::border`], [`El::fill`] (shown behind
    /// the image while loading, on error, or through transparency), [`El::opacity`],
    /// [`El::layer_opacity`], [`El::rotate`], [`El::image_filter`], [`El::surface_anchor`],
    /// [`El::surface_unscaled`], scroll viewports and enclosing rounded clips.
    ///
    /// Accepts `http:`, `https:`, and relative URLs (excluding scheme-relative `//...`). Invalid
    /// URLs are ignored cleanly. On native and headless targets the element lays out normally and
    /// draws its own fill and border without fetching `url`.
    ///
    /// **Stacking note:** on web the `<img>` layer sits above the canvas (with `pointer-events:
    /// none`), so canvas-drawn overlays, popovers or sheets cannot paint over it, and
    /// canvas-only effects (`El::blur`, `El::backdrop_blur`, `El::effect`, `El::pixels_tint`)
    /// do not apply to it.
    pub fn web_image(self, url: impl Into<String>) -> Self {
        self.set_web_image(url.into(), None)
    }

    /// Like [`El::web_image`], keeping the image's aspect ratio: [`SurfaceFit::Fit`](crate::SurfaceFit::Fit)
    /// maps to CSS `object-fit: contain`, [`SurfaceFit::Fill`](crate::SurfaceFit::Fill) to
    /// `object-fit: cover`, and [`SurfaceFit::ScaleDown`](crate::SurfaceFit::ScaleDown) to
    /// `object-fit: scale-down` (`Stretch` maps to `fill`). Combine with [`El::surface_anchor`]
    /// to set `object-position`.
    pub fn web_image_fit(self, url: impl Into<String>, fit: crate::SurfaceFit) -> Self {
        self.set_web_image(url.into(), Some(fit))
    }

    fn set_web_image(mut self, url: String, fit: Option<crate::SurfaceFit>) -> Self {
        let valid = crate::open_url::check_image_url(&url).ok();
        if valid.is_some() || self.vis.cold.web_image.is_some() {
            let cold = self.vis.cold_mut();
            cold.web_image = valid.map(|u| Rc::new(WebImage { url: Arc::from(u), fit }));
            if cold.web_image.is_some() {
                cold.pixels = None;
                cold.pixels_fit = None;
                cold.pixels_wrap = None;
            }
        }
        self
    }
}


#[inline]
#[doc(hidden)] pub fn css_fit(fit: Option<crate::SurfaceFit>, unscaled: bool) -> &'static str {
    if unscaled {
        "none"
    } else {
        match fit {
            None | Some(crate::SurfaceFit::Stretch) => "fill",
            Some(crate::SurfaceFit::Fit) => "contain",
            Some(crate::SurfaceFit::Fill) => "cover",
            Some(crate::SurfaceFit::ScaleDown) => "scale-down",
        }
    }
}

#[inline]
#[doc(hidden)] pub fn css_position(anchor: [crate::Align; 2]) -> &'static str {
    match anchor {
        [crate::Align::Start, crate::Align::Start] => "0% 0%",
        [crate::Align::Start, crate::Align::Center] => "0% 50%",
        [crate::Align::Start, crate::Align::End] => "0% 100%",
        [crate::Align::Center, crate::Align::Start] => "50% 0%",
        [crate::Align::Center, crate::Align::Center] => "50% 50%",
        [crate::Align::Center, crate::Align::End] => "50% 100%",
        [crate::Align::End, crate::Align::Start] => "100% 0%",
        [crate::Align::End, crate::Align::Center] => "100% 50%",
        [crate::Align::End, crate::Align::End] => "100% 100%",
    }
}
