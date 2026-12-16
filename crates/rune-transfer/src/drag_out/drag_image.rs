//! The picture a drag shows under the pointer ([`DragImage`]).

#[cfg(not(target_arch = "wasm32"))]
use rune_core::color::Color;
#[cfg(all(not(target_arch = "wasm32"), feature = "png"))]
use rune_core::color::{srgb_decode, srgb_encode};

use super::encode_png;

/// The picture a drag shows under the pointer, as PNG data.
#[derive(Clone, Debug, PartialEq)]
pub struct DragImage {
    png: Vec<u8>,
    /// Display size in points; `None` draws one pixel per point at the window's scale.
    size: Option<(f32, f32)>,
    pub(super) placement: Placement,
}

/// Where a drag image starts, in window points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Placement {
    /// Centred under the press.
    Pointer,
    /// Over the element's top-left, at the element's full (unclipped) size unless sized.
    Element,
    /// Positioned so `(x, y)` in image-local points sits under the press.
    Hotspot(f32, f32),
    /// Top-left at this point, at the image's own size (the snapshot's pixel-aligned crop).
    #[cfg(not(target_arch = "wasm32"))]
    At(f32, f32),
}

impl DragImage {
    pub fn png(bytes: impl Into<Vec<u8>>) -> Self { Self { png: bytes.into(), size: None, placement: Placement::Pointer } }

    /// Straight-alpha sRGB RGBA8 pixels. `None` if `pixels` isn't `width * height * 4` bytes.
    pub fn rgba(width: u32, height: u32, pixels: &[u8]) -> Option<Self> {
        encode_png(width, height, pixels).map(Self::png)
    }

    /// Draw it this many points wide and high.
    /// Places the image at an exact window-point origin (used by GPU element snapshots).
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn at_origin(mut self, x: f32, y: f32) -> Self {
        self.placement = Placement::At(x, y);
        self
    }

    pub fn size(mut self, width: f32, height: f32) -> Self {
        self.size = Some((width, height));
        self
    }

    /// Start the drag with the image over the element, filling its bounds (scaled to fit), as
    /// the default snapshot does, instead of centred under the pointer. Use it for a picture
    /// rendered at the element's size, so the drag appears to lift the element itself. With
    /// [`DragImage::size`] it keeps that size, from the element's top-left. A row scrolled
    /// partly out of view still gets its whole size, not the visible strip.
    pub fn over_element(mut self) -> Self {
        self.placement = Placement::Element;
        self
    }

    /// Position the image so the image-local point `(x, y)` in points sits directly under the
    /// pointer instead of centring the image under the press. Non-finite values are treated as
    /// `0.0`.
    ///
    /// ```
    /// # use rune_transfer::DragImage;
    /// let img = DragImage::rgba(4, 4, &[0; 64]).unwrap().size(48.0, 48.0).hotspot(12.0, 12.0);
    /// assert_eq!(img.hotspot_point(), Some((12.0, 12.0)));
    /// ```
    pub fn hotspot(mut self, x: f32, y: f32) -> Self {
        let x = if x.is_finite() { x } else { 0.0 };
        let y = if y.is_finite() { y } else { 0.0 };
        self.placement = Placement::Hotspot(x, y);
        self
    }

    /// The image-local hotspot in points set by [`DragImage::hotspot`], if any.
    pub fn hotspot_point(&self) -> Option<(f32, f32)> {
        match self.placement {
            Placement::Hotspot(x, y) => Some((x, y)),
            _ => None,
        }
    }

    pub fn png_data(&self) -> &[u8] { &self.png }
    pub fn points(&self) -> Option<(f32, f32)> { self.size }

    /// Aligns a framebuffer-cropped element snapshot (`Placement::At`) to `bounds` when an in-app
    /// drag handed off away from `rect`, preserving the original grab offset under `press`.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub fn align_snapshot_to_bounds(&mut self, rect: [f32; 4], bounds: [f32; 4], press: (f32, f32)) {
        if !matches!(self.placement, Placement::At(..)) { return; }
        let inside_rect = press.0 >= rect[0] && press.0 <= rect[0] + rect[2]
            && press.1 >= rect[1] && press.1 <= rect[1] + rect[3];
        let bounds_moved = (bounds[0] - rect[0]).abs() > 0.5 || (bounds[1] - rect[1]).abs() > 0.5;
        if !inside_rect && bounds_moved {
            self.placement = Placement::Element;
        }
    }

    /// Where the drag image starts, x, y, w, h in window points: `bounds` is the element's
    /// unclipped rect, and `natural` the image's size in points when [`DragImage::size`]
    /// wasn't set.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub fn frame(&self, bounds: [f32; 4], press: (f32, f32), natural: (f32, f32)) -> [f32; 4] {
        let (w, h) = self.size.unwrap_or(natural);
        match self.placement {
            Placement::Pointer => [press.0 - w / 2.0, press.1 - h / 2.0, w, h],
            Placement::Element => {
                let (w, h) = self.size.unwrap_or((bounds[2], bounds[3]));
                let clamp_finite = |v: f32| if v.is_finite() { v.max(1.0) } else { v };
                [bounds[0], bounds[1], clamp_finite(w), clamp_finite(h)]
            }
            Placement::Hotspot(hx, hy) => [press.0 - hx, press.1 - hy, w, h],
            #[cfg(not(target_arch = "wasm32"))]
            Placement::At(x, y) => [x, y, w, h],
        }
    }

    /// The image composited over an opaque `backing`, blended in linear light as the window
    /// blends. `None` if the PNG doesn't decode.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    pub fn over(&self, backing: Color) -> Option<Self> {
        #[cfg(feature = "png")]
        {
            let mut rgba = rune_image::png_rgba8(&self.png).ok()?;
            let bg = [backing.r, backing.g, backing.b];
            for p in rgba.pixels_mut() {
                let a = p[3] as f32 / 255.0;
                for c in 0..3 {
                    let v = srgb_decode(p[c] as f32 / 255.0) * a + bg[c] * (1.0 - a);
                    p[c] = (srgb_encode(v) * 255.0).round().clamp(0.0, 255.0) as u8;
                }
                p[3] = 255;
            }
            let png = encode_png(rgba.width(), rgba.height(), rgba.as_raw())?;
            // Every other field is `Copy`, so the old PNG bytes are never cloned.
            Some(Self { png, size: self.size, placement: self.placement })
        }
        #[cfg(not(feature = "png"))]
        {
            let _ = backing;
            None
        }
    }
}
