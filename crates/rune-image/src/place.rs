//! Alignment and aspect-preserving placement for surfaces and pixel buffers: which edge a spare
//! or cropped side is shared from, and whether the frame is scaled at all.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
}

/// How an image or surface fits inside its element rectangle (`El::pixels_fit`,
/// `El::native_surface`, `El::video`, `El::web_image_fit`): preserving its aspect ratio
/// ([`Self::Fit`], [`Self::Fill`], [`Self::ScaleDown`]) or stretching it to the rectangle
/// ([`Self::Stretch`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SurfaceFit {
    /// Scales uniformly so the whole image is visible, letterboxing or pillarboxing any spare
    /// space (`object-fit: contain`).
    #[default]
    Fit,
    /// Scales uniformly so the entire element is covered, cropping any overflow
    /// (`object-fit: cover`).
    Fill,
    /// Scales each axis independently so the whole image fills the element rectangle exactly,
    /// ignoring its aspect ratio (`object-fit: fill`).
    Stretch,
    /// Like [`Self::Fit`], but never enlarges past one texel per device pixel: an image that fits
    /// inside the element draws at 1:1 (like `El::surface_unscaled`), and a larger one scales down
    /// uniformly (`object-fit: scale-down` at display scale 1; CSS `object-fit: scale-down` in
    /// `El::web_image_fit` and HTML export).
    ScaleDown,
}

impl SurfaceFit {
    /// Computes the drawn rectangle `[x, y, w, h]` (in element-local device pixels relative to
    /// the element's top-left `[0.0, 0.0]`) and visible source crop fractions `[x0, y0, x1, y1]`
    /// (in `0.0..=1.0`) for an image of `image_size` inside `element_size` at rest (whole-pixel
    /// snapping enabled, `scale = 1.0`).
    ///
    /// Shares the exact `fit_in` helper used when painting `El::pixels_fit`. Returns `None` when
    /// `image_size` has a zero side, `element_size` is non-positive or non-finite, or the visible
    /// crop span collapses to zero.
    ///
    /// ```
    /// use rune_image::{SurfaceFit, SurfacePlace};
    ///
    /// let (rect, crop) = SurfaceFit::Fit
    ///     .placement(SurfacePlace::CENTRED, [100.0, 100.0], (300, 100))
    ///     .unwrap();
    /// assert_eq!(rect, [0.0, 34.0, 100.0, 33.0]);
    /// assert_eq!(crop, [0.0, 0.0, 1.0, 1.0]);
    /// ```
    pub fn placement(
        self,
        place: SurfacePlace,
        element_size: [f32; 2],
        image_size: (u32, u32),
    ) -> Option<([f32; 4], [f32; 4])> {
        placement_px(Some(self), place, element_size, image_size, 1.0, 1.0)
    }

    /// HiDPI counterpart to [`Self::placement`]: accepts `element_size` in logical layout points
    /// together with the display scale factor `scale` (`Env::scale`, device pixels per logical
    /// point), snaps on the device-pixel grid, and returns the drawn rectangle in element-local
    /// logical points alongside the visible source crop fractions `[x0, y0, x1, y1]`.
    ///
    /// Because this helper takes only `element_size` (without the element's window-space origin),
    /// exact device-pixel parity with `El::pixels_fit` holds when the element starts at window
    /// origin `[0.0, 0.0]`; a non-zero window origin can shift edge-pair rounding and `grid(v, s)`
    /// quantization by up to ±1 device pixel.
    ///
    /// Returns `None` when `scale` is non-positive or non-finite, or under the same conditions as
    /// [`Self::placement`].
    ///
    /// ```
    /// use rune_image::{SurfaceFit, SurfacePlace};
    ///
    /// let (rect, crop) = SurfaceFit::Fit
    ///     .placement_scaled(SurfacePlace::CENTRED, [100.0, 100.0], (300, 100), 2.0)
    ///     .unwrap();
    /// assert_eq!(rect, [0.0, 33.5, 100.0, 33.5]);
    /// assert_eq!(crop, [0.0, 0.0, 1.0, 1.0]);
    /// ```
    pub fn placement_scaled(
        self,
        place: SurfacePlace,
        element_size: [f32; 2],
        image_size: (u32, u32),
        scale: f32,
    ) -> Option<([f32; 4], [f32; 4])> {
        let (rect, crop) = placement_px(Some(self), place, element_size, image_size, scale, 1.0)?;
        let logical = [rect[0] / scale, rect[1] / scale, rect[2] / scale, rect[3] / scale];
        if !logical.iter().all(|v| v.is_finite()) || !(logical[2] > 0.0 && logical[3] > 0.0) {
            return None;
        }
        Some((logical, crop))
    }

    /// Maps an element-local `point` (`[x, y]` in device pixels at rest, `scale = 1.0`) to
    /// continuous source pixel coordinates `[sx, sy]` in `[0.0, image_size.0] × [0.0, image_size.1]`,
    /// inverting the exact whole-pixel-snapped placement drawn by `El::pixels_fit`.
    ///
    /// Source texel `(ix, iy)` covers `[ix, ix + 1) × [iy, iy + 1)` with centre `(ix + 0.5, iy + 0.5)`.
    /// To convert `[sx, sy]` to a clamped integer texel index, use
    /// `[(sx.floor() as u32).min(w - 1), (sy.floor() as u32).min(h - 1)]`.
    ///
    /// Returns `None` when `point` lies outside the drawn image rectangle (such as in a
    /// letterbox/pillarbox band or outside the element), when `image_size` has a zero side, when
    /// `element_size` is non-positive or non-finite, or when `point` is non-finite.
    ///
    /// Note: when a `Pixels` image is cropped at one texel per device pixel at rest (oversized
    /// `SurfacePlace::unscaled` or `SurfaceFit::Fill` at unit scale), `fit_in` snaps the crop
    /// origin onto a whole texel so bilinear sampling stays crisp, while scaled crops keep exact
    /// fractional origins; this function matches the same crop window `[x0, y0, x1, y1]`.
    ///
    /// For logical layout coordinates (`PointerEvent`, `Drag`) on HiDPI displays (`Env::scale != 1.0`),
    /// use [`Self::source_point_scaled`]. For drags that leave the image, use
    /// [`Self::source_point_clamped`].
    ///
    /// ```
    /// use rune_image::{SurfaceFit, SurfacePlace};
    ///
    /// // 300x100 in 100x100 snaps to y = 34..67 at rest (naive unsnapped math starts at 33.33).
    /// assert_eq!(
    ///     SurfaceFit::Fit.source_point(SurfacePlace::CENTRED, [100.0, 100.0], (300, 100), [50.0, 33.5]),
    ///     None,
    /// );
    /// assert_eq!(
    ///     SurfaceFit::Fit.source_point(SurfacePlace::CENTRED, [100.0, 100.0], (300, 100), [50.0, 34.0]),
    ///     Some([150.0, 0.0]),
    /// );
    /// ```
    pub fn source_point(
        self,
        place: SurfacePlace,
        element_size: [f32; 2],
        image_size: (u32, u32),
        point: [f32; 2],
    ) -> Option<[f32; 2]> {
        source_point_for_fit(Some(self), place, element_size, image_size, point, 1.0, 1.0, false)
    }

    /// Like [`Self::source_point`], clamping `point` onto the drawn visible image rectangle so
    /// pointer drags that leave the image (into a letterbox band or past an element edge) stay on
    /// the nearest visible source edge.
    ///
    /// Still returns `None` when `image_size` has a zero side, `element_size` is non-positive or
    /// non-finite, or `point` is non-finite.
    ///
    /// ```
    /// use rune_image::{SurfaceFit, SurfacePlace};
    ///
    /// assert_eq!(
    ///     SurfaceFit::Fit.source_point_clamped(SurfacePlace::CENTRED, [100.0, 100.0], (300, 100), [50.0, 10.0]),
    ///     Some([150.0, 0.0]),
    /// );
    /// ```
    pub fn source_point_clamped(
        self,
        place: SurfacePlace,
        element_size: [f32; 2],
        image_size: (u32, u32),
        point: [f32; 2],
    ) -> Option<[f32; 2]> {
        source_point_for_fit(Some(self), place, element_size, image_size, point, 1.0, 1.0, true)
    }

    /// HiDPI counterpart to [`Self::source_point`]: accepts `element_size` and `point` in logical
    /// layout points (as reported by `PointerEvent` and `Drag`) together with `scale`
    /// (`Env::scale`, device pixels per logical point), applies whole-pixel snapping on the
    /// device-pixel grid (and one texel per device pixel when `place.unscaled` is `true`), and
    /// returns continuous source pixel coordinates `[sx, sy]`.
    ///
    /// Because this helper takes only `element_size` (without the element's window-space origin),
    /// exact device-pixel parity with `El::pixels_fit` holds when the element starts at window
    /// origin `[0.0, 0.0]`; a non-zero window origin can shift edge-pair rounding and `grid(v, s)`
    /// quantization by up to ±1 device pixel.
    ///
    /// Returns `None` when `scale` is non-positive or non-finite, or under the same conditions as
    /// [`Self::source_point`].
    ///
    /// ```
    /// use rune_image::{SurfaceFit, SurfacePlace};
    ///
    /// // At 2x scale, 100x100 pt is 200x200 device px -> 300x100 snaps to y = 67..134 px (33.5..67.0 pt).
    /// assert_eq!(
    ///     SurfaceFit::Fit.source_point_scaled(SurfacePlace::CENTRED, [100.0, 100.0], (300, 100), [50.0, 33.5], 2.0),
    ///     Some([150.0, 0.0]),
    /// );
    /// assert_eq!(
    ///     SurfaceFit::Fit.source_point_scaled(SurfacePlace::CENTRED, [100.0, 100.0], (300, 100), [50.0, 33.25], 2.0),
    ///     None,
    /// );
    /// ```
    pub fn source_point_scaled(
        self,
        place: SurfacePlace,
        element_size: [f32; 2],
        image_size: (u32, u32),
        point: [f32; 2],
        scale: f32,
    ) -> Option<[f32; 2]> {
        source_point_for_fit(Some(self), place, element_size, image_size, point, scale, 1.0, false)
    }

    /// Clamped HiDPI counterpart to [`Self::source_point_scaled`] for drags in logical layout
    /// points that leave the drawn image.
    ///
    /// Returns `None` when `scale` is non-positive or non-finite, or when `image_size`,
    /// `element_size`, or `point` is empty or non-finite.
    pub fn source_point_clamped_scaled(
        self,
        place: SurfacePlace,
        element_size: [f32; 2],
        image_size: (u32, u32),
        point: [f32; 2],
        scale: f32,
    ) -> Option<[f32; 2]> {
        source_point_for_fit(Some(self), place, element_size, image_size, point, scale, 1.0, true)
    }
}

/// How an image scales when its drawn size differs from its source texels (`El::image_filter`).
///
/// Matches CSS `image-rendering: auto` ([`Self::Linear`], the default) and
/// `image-rendering: pixelated` ([`Self::Nearest`]), and `wgpu::FilterMode::{Linear, Nearest}`.
///
/// ```
/// use rune_image::ImageFilter;
///
/// assert_eq!(ImageFilter::default(), ImageFilter::Linear);
/// assert_ne!(ImageFilter::Nearest, ImageFilter::Linear);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImageFilter {
    /// Bilinear interpolation between neighbouring texels, using prefiltered mip levels when
    /// scaled down (the default).
    #[default]
    Linear,
    /// Nearest-neighbour (point) sampling from mip level 0, keeping crisp hard texel edges for
    /// pixel art, sprites, and zoomed bitmaps.
    Nearest,
}

/// How an image fills the area of an element outside its placed rectangle
/// (`El::pixels_wrap`, `El::pixels_tile`).
///
/// Matches Skia `SkTileMode::{kRepeat, kMirror, kClamp}`, wgpu
/// `AddressMode::{Repeat, MirrorRepeat, ClampToEdge}`, and Metal `MTLSamplerAddressMode`.
///
/// ```
/// use rune_image::PixelsWrap;
///
/// assert_ne!(PixelsWrap::Repeat, PixelsWrap::Mirror);
/// assert_ne!(PixelsWrap::Mirror, PixelsWrap::Extend);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PixelsWrap {
    /// Tile copies of the image side by side along both axes (CSS `background-repeat: repeat`,
    /// Skia `kRepeat`, `wgpu::AddressMode::Repeat`).
    Repeat,
    /// Reflect alternating tiles across every edge so adjacent copies meet seamlessly
    /// (Skia `kMirror`, `wgpu::AddressMode::MirrorRepeat`).
    Mirror,
    /// Extend the image's outermost edge rows, edge columns, and corner texels to the element's
    /// bounds (Skia `kClamp`, `wgpu::AddressMode::ClampToEdge`).
    Extend,
}

/// Anchor and 1:1 scaling options for a surface or `pixels_fit` element, matching
/// `El::surface_anchor` and `El::surface_unscaled`. The default centres and scales by
/// [`SurfaceFit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfacePlace {
    /// `[horizontal, vertical]` anchor controlling which edge spare space (`Fit`) or cropped
    /// overflow (`Fill` / oversized `unscaled`) sticks to.
    pub anchor: [Align; 2],
    /// When `true`, draw one texel per device pixel and ignore [`SurfaceFit`].
    pub unscaled: bool,
}

impl SurfacePlace {
    /// Centred on both axes and scaled by [`SurfaceFit`] (the default).
    pub const CENTRED: SurfacePlace = SurfacePlace { anchor: [Align::Center; 2], unscaled: false };

    /// Creates a scaled placement anchored at `(horizontal, vertical)`.
    #[inline]
    pub const fn anchored(horizontal: Align, vertical: Align) -> Self {
        Self { anchor: [horizontal, vertical], unscaled: false }
    }

    /// Sets whether the image draws at one texel per device pixel (`El::surface_unscaled`).
    #[inline]
    pub const fn with_unscaled(self, unscaled: bool) -> Self {
        Self { unscaled, ..self }
    }
}

impl Default for SurfacePlace {
    fn default() -> Self { Self::CENTRED }
}

impl SurfacePlace {
    /// How much of the spare (or cropped) space along each axis lies before the image.
    pub fn share(self) -> [f32; 2] {
        self.anchor.map(|a| match a {
            Align::Start => 0.0,
            Align::Center => 0.5,
            Align::End => 1.0,
        })
    }
}

/// Tolerance within which a uniform scale factor is treated as one texel per device pixel.
const UNIT_SCALE_EPS: f32 = 1e-6;

/// Where an image of `size` texels draws in `rect` ([x, y, w, h], device pixels) and which window
/// of it shows, as fractions [x0, y0, x1, y1]. `None` and `Stretch` draw across the whole
/// rect; `Fit` letterboxes (on whole pixels at unscaled rest, continuous while scaled);
/// `ScaleDown` draws at 1:1 when the image fits and behaves like `Fit` otherwise; `Fill`
/// keeps the rect and crops the overflow. Spare space and overflow split by `place`'s anchor
/// (centred by default); an unscaled place draws one texel per pixel and crops or leaves the rest
/// empty.
#[doc(hidden)]
pub fn fit(
    fit: Option<SurfaceFit>,
    place: SurfacePlace,
    rect: [f32; 4],
    size: (u32, u32),
) -> ([f32; 4], [f32; 4]) {
    fit_in(fit, place, rect, size, 1.0)
}

#[doc(hidden)]
pub fn fit_in(
    fit: Option<SurfaceFit>,
    place: SurfacePlace,
    rect: [f32; 4],
    size: (u32, u32),
    snap_weight: f32,
) -> ([f32; 4], [f32; 4]) {
    fit_in_exact(fit, place, rect, [rect[2], rect[3]], size, snap_weight)
}

/// Like [`fit_in`], taking the unsnapped layout size `exact_size` (`[w, h]`, device pixels) so
/// `SurfaceFit::Fit` computes its scale from the exact box rather than the pixel-snapped `rect`.
/// An axis whose exact letterbox margin is under one device pixel covers the snapped `rect` edge
/// to edge, preventing 1 px slivers and jitter when a same-aspect box crosses fractional pixels.
#[doc(hidden)]
pub fn fit_in_exact(
    fit: Option<SurfaceFit>,
    place: SurfacePlace,
    rect: [f32; 4],
    exact_size: [f32; 2],
    size: (u32, u32),
    snap_weight: f32,
) -> ([f32; 4], [f32; 4]) {
    let whole = [0.0, 0.0, 1.0, 1.0];
    let [x, y, w, h] = rect;
    let (iw, ih) = (size.0 as f32, size.1 as f32);
    if fit.is_none() || iw <= 0.0 || ih <= 0.0 || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return (rect, whole);
    }
    let [kx, ky] = place.share();
    let u = if (w - w.round()).abs() < 1.0 / 512.0 && (h - h.round()).abs() < 1.0 / 512.0 && !snap_weight.is_nan() {
        snap_weight.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let blend = |exact: [f32; 4], snapped: [f32; 4]| {
        if u <= 0.0 {
            exact
        } else if u >= 1.0 {
            snapped
        } else {
            std::array::from_fn(|i| exact[i] + (snapped[i] - exact[i]) * u)
        }
    };
    if place.unscaled || (fit == Some(SurfaceFit::ScaleDown) && iw <= w && ih <= h) {
        let (dw, dh) = (iw.min(w), ih.min(h));
        let (sx, sy) = (dw / iw, dh / ih);
        let ((x0, x1), (y0, y1)) = (window(sx, kx), window(sy, ky));
        let exact = [x + (w - dw) * kx, y + (h - dh) * ky, dw, dh];
        let snapped = [x + ((w - dw) * kx).round(), y + ((h - dh) * ky).round(), dw, dh];
        let crop = [x0, y0, x1, y1];
        let crop = if u > 0.0 {
            blend(crop, snap_unit_crop(size, [dw, dh], [kx, ky]))
        } else {
            crop
        };
        return (blend(exact, snapped), crop);
    }
    if fit == Some(SurfaceFit::Stretch) {
        return (rect, whole);
    }
    if matches!(fit, Some(SurfaceFit::Fit | SurfaceFit::ScaleDown)) {
        let (we, he) = if exact_size[0].is_finite()
            && exact_size[1].is_finite()
            && exact_size[0] > 0.0
            && exact_size[1] > 0.0
        {
            (exact_size[0], exact_size[1])
        } else {
            (w, h)
        };
        let (we64, he64, iw64, ih64) = (f64::from(we), f64::from(he), f64::from(size.0), f64::from(size.1));
        let (ew64, eh64) = if we64 * ih64 <= he64 * iw64 {
            (we64, we64 * ih64 / iw64)
        } else {
            (he64 * iw64 / ih64, he64)
        };
        let (ew, eh) = (ew64 as f32, eh64 as f32);
        let (min_w, min_h) = (w.min(1.0), h.min(1.0));
        let dw = if we == w { ew } else { (f64::from(w) * (ew64 / we64)) as f32 }.clamp(min_w, w);
        let dh = if he == h { eh } else { (f64::from(h) * (eh64 / he64)) as f32 }.clamp(min_h, h);
        let exact = [x + (w - dw) * kx, y + (h - dh) * ky, dw, dh];
        if u <= 0.0 {
            return (exact, whole);
        }
        let sw = if we64 - ew64 < 1.0 { w } else { ew.round().clamp(min_w, w) };
        let sh = if he64 - eh64 < 1.0 { h } else { eh.round().clamp(min_h, h) };
        let snapped = [x + ((w - sw) * kx).round(), y + ((h - sh) * ky).round(), sw, sh];
        return (blend(exact, snapped), whole);
    }
    let k = (w / iw).max(h / ih);
    if !(k > 0.0 && k.is_finite()) { return (rect, whole); }
    let (sx, sy) = ((w / (iw * k)).clamp(0.0, 1.0), (h / (ih * k)).clamp(0.0, 1.0));
    let ((x0, x1), (y0, y1)) = (window(sx, kx), window(sy, ky));
    let crop = [x0, y0, x1, y1];
    if u > 0.0 && (k - 1.0).abs() < UNIT_SCALE_EPS {
        return (rect, blend(crop, snap_unit_crop(size, [w / k, h / k], [kx, ky])));
    }
    (rect, crop)
}

/// Computes a crop window `[x0, y0, x1, y1]` whose origin sits on whole texels while keeping the
/// visible span `shown` and staying inside `[0.0, 1.0]`. Used when an image draws at one texel per
/// device pixel at rest so an odd centred overflow does not start on a half-texel and blur.
fn snap_unit_crop(size: (u32, u32), shown: [f32; 2], share: [f32; 2]) -> [f32; 4] {
    let axis = |n: u32, vis: f32, k: f32| -> (f32, f32) {
        let n = f64::from(n);
        let vis = f64::from(vis).clamp(0.0, n);
        let hidden = (n - vis).max(0.0);
        // Round half away from zero in `f64` so every `u32` odd overflow puts the extra hidden
        // texel before the crop (matching `image_rect` and spare-margin rounding) without `f32`
        // drift, and clamp to `hidden.floor()` so near-integer boxes never push the end past `n`.
        let start = (hidden * f64::from(k)).round().clamp(0.0, hidden.floor());
        let end = (start + vis).min(n);
        ((start / n) as f32, (end / n) as f32)
    };
    let (x0, x1) = axis(size.0, shown[0], share[0]);
    let (y0, y1) = axis(size.1, shown[1], share[1]);
    [x0, y0, x1, y1]
}

/// The visible fraction `[a, b]` of an axis when `span` of it shows and `share` of the hidden part lies before.
fn window(span: f32, share: f32) -> (f32, f32) {
    if share == 0.5 { return ((1.0 - span) * 0.5, (1.0 + span) * 0.5); }
    let a = (1.0 - span) * share;
    (a, a + span)
}

/// Quantizes a device-pixel extent onto the 1/64 px grid, matching the runtime's
/// `pixel_snap::quantize_px` while leaving extreme magnitudes untouched to avoid `f32` overflow.
#[inline]
fn quantize_px(v: f32) -> f32 {
    if v.abs() < 131_072.0 { (v * 64.0).round() / 64.0 + 0.0 } else { v }
}

/// Converts a logical extent `v_pt` to device pixels via the runtime's `grid(v, s) * s`
/// 1/64 px round-trip (`paint/build.rs`), falling back to `v_pt * scale` on extreme magnitudes
/// to avoid `f32` overflow.
#[inline]
fn grid_px(v_pt: f32, scale: f32) -> f32 {
    let px = v_pt * scale;
    if px.abs() < 131_072.0 {
        let q = 64.0 * scale;
        if q.is_finite() && q > 0.0 {
            let v_q = (v_pt * q).round() / q;
            if v_q.is_finite() {
                return v_q * scale;
            }
        }
    }
    px
}

/// Snaps a single origin-aligned logical extent `(box_len, exact)` in device pixels identically
/// to the runtime's `paint/build.rs` + `pixel_snap` edge snapper at rest (`snap_weight = 1.0`)
/// or while easing.
#[inline]
pub(crate) fn snap_box_axis(v_pt: f32, scale: f32, snap_weight: f32) -> (f32, f32) {
    let raw = v_pt * scale;
    let u = if snap_weight.is_nan() { 0.0 } else { snap_weight.clamp(0.0, 1.0) };
    if u <= 0.0 {
        return (raw, raw);
    }
    let exact = grid_px(v_pt, scale);
    let rest = quantize_px(exact);
    if rest < 0.5 {
        return (exact, exact);
    }
    let snapped = (rest + 0.5).floor().max(1.0);
    let box_len = if u >= 1.0 { snapped } else { rest + (snapped - rest) * u };
    (box_len, exact)
}

/// Device-pixel placement `(rect, crop)` for `element_size` logical points at display scale
/// `scale`, sharing [`fit_in_exact`] directly with `El::pixels_fit` rendering.
pub(crate) fn placement_px(
    fit: Option<SurfaceFit>,
    place: SurfacePlace,
    element_size: [f32; 2],
    image_size: (u32, u32),
    scale: f32,
    snap_weight: f32,
) -> Option<([f32; 4], [f32; 4])> {
    if image_size.0 == 0 || image_size.1 == 0 || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let [ew, eh] = element_size;
    if !ew.is_finite() || !eh.is_finite() || ew <= 0.0 || eh <= 0.0 {
        return None;
    }
    let (w, h) = (ew * scale, eh * scale);
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let (box_w, exact_w) = snap_box_axis(ew, scale, snap_weight);
    let (box_h, exact_h) = snap_box_axis(eh, scale, snap_weight);
    let (rect, crop) = fit_in_exact(
        fit,
        place,
        [0.0, 0.0, box_w, box_h],
        [exact_w, exact_h],
        image_size,
        snap_weight,
    );
    if !rect.iter().all(|v| v.is_finite()) || !(rect[2] > 0.0 && rect[3] > 0.0) {
        return None;
    }
    if !crop.iter().all(|v| v.is_finite()) || !(crop[2] > crop[0] && crop[3] > crop[1]) {
        return None;
    }
    Some((rect, crop))
}

/// Maps `point` (element-local logical points at display scale `scale`) onto continuous source
/// pixel coordinates `[sx, sy]` in `[0.0, image_size.0] × [0.0, image_size.1]`, inverting
/// [`fit_in_exact`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn source_point_for_fit(
    fit: Option<SurfaceFit>,
    place: SurfacePlace,
    element_size: [f32; 2],
    image_size: (u32, u32),
    point: [f32; 2],
    scale: f32,
    snap_weight: f32,
    clamp: bool,
) -> Option<[f32; 2]> {
    if !point[0].is_finite() || !point[1].is_finite() {
        return None;
    }
    let (rect, crop) = placement_px(fit, place, element_size, image_size, scale, snap_weight)?;
    let [px, py] = [point[0] * scale, point[1] * scale];
    if px.is_nan() || py.is_nan() {
        return None;
    }
    let [dx, dy, dw, dh] = rect;
    let (rx, ry) = (dx + dw, dy + dh);
    if !rx.is_finite() || !ry.is_finite() {
        return None;
    }
    if !clamp
        && (!in_axis(point[0], px, dx, dw, rx, scale)
            || !in_axis(point[1], py, dy, dh, ry, scale))
    {
        return None;
    }
    let tx = axis_fraction(px, dx, dw, rx);
    let ty = axis_fraction(py, dy, dh, ry);
    let (iw, ih) = (image_size.0 as f32, image_size.1 as f32);
    let (lo_x, hi_x) = (crop[0] * iw, crop[2] * iw);
    let (lo_y, hi_y) = (crop[1] * ih, crop[3] * ih);
    let sx = (lo_x + (hi_x - lo_x) * tx).clamp(lo_x, hi_x);
    let sy = (lo_y + (hi_y - lo_y) * ty).clamp(lo_y, hi_y);
    (sx.is_finite() && sy.is_finite()).then_some([sx, sy])
}

/// Checks whether `pt` lies within the exact logical span
/// `[start_px / scale, start_px / scale + len_px / scale]` returned by
/// `SurfaceFit::placement_scaled`, falling back to device pixels only if the logical bounds
/// overflow. Comparing in logical space first accepts exact `placement_scaled` corners without
/// 1-ULP multiplication rejection while strictly rejecting `f32::next_up` / `f32::next_down`
/// points outside the logical rectangle.
#[inline]
fn in_axis(pt: f32, px: f32, start_px: f32, len_px: f32, end_px: f32, scale: f32) -> bool {
    let lo = start_px / scale;
    let hi = lo + len_px / scale;
    if lo.is_finite() && hi.is_finite() {
        pt >= lo && pt <= hi
    } else {
        px >= start_px && px <= end_px
    }
}

#[inline]
fn axis_fraction(p: f32, start: f32, len: f32, end: f32) -> f32 {
    if p <= start {
        0.0
    } else if p >= end {
        1.0
    } else {
        ((p - start) / len).clamp(0.0, 1.0)
    }
}

/// The image's rect in device pixels inside `node` ([x, y, w, h]); it may overflow the node, which
/// then crops it. `unscaled` draws one texel per device pixel and ignores `fit`. Returns an empty
/// finite rect (`[node[0], node[1], 0.0, 0.0]`, or `[0.0; 4]` when the node origin is non-finite)
/// when `source` has a zero side, `node` is non-positive or non-finite, or scaling overflows.
pub fn image_rect(node: [f32; 4], source: [u32; 2], fit: SurfaceFit, place: SurfacePlace) -> [f32; 4] {
    let [nx, ny, nw, nh] = node;
    if !nx.is_finite() || !ny.is_finite() {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let empty = [nx, ny, 0.0, 0.0];
    if source[0] == 0
        || source[1] == 0
        || !nw.is_finite()
        || !nh.is_finite()
        || nw <= 0.0
        || nh <= 0.0
    {
        return empty;
    }
    let (sw, sh) = (source[0] as f32, source[1] as f32);
    let scale = if place.unscaled {
        1.0
    } else {
        let (a, b) = (nw / sw, nh / sh);
        match fit {
            SurfaceFit::Fit => a.min(b),
            SurfaceFit::Fill => a.max(b),
            // Each axis reaches the node's edge: the rect is the node itself.
            SurfaceFit::Stretch => return node,
            SurfaceFit::ScaleDown => a.min(b).min(1.0),
        }
    };
    if !(scale > 0.0 && scale.is_finite()) {
        return empty;
    }
    let [kx, ky] = place.share();
    let (w, h) = (sw * scale, sh * scale);
    let x = nx + (nw - w) * kx;
    let y = ny + (nh - h) * ky;
    // At unit scale favour sharp shared text over a subpixel translation of its image.
    let rect = if (scale - 1.0).abs() < UNIT_SCALE_EPS { [x.round(), y.round(), w, h] } else { [x, y, w, h] };
    if rect.iter().all(|v| v.is_finite()) && rect[2] > 0.0 && rect[3] > 0.0 {
        rect
    } else {
        empty
    }
}

mod surface;

#[doc(hidden)]
pub use surface::{SurfaceRevision, SurfaceStamp};
pub use surface::{ImportResidency, SURFACE_FLAG_INVERT, SurfaceDraw};

#[cfg(test)]
#[path = "place_tests.rs"]
mod tests;
