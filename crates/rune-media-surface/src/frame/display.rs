//! Normalized video display geometry: coded-vs-display crop, sample aspect ratio (SAR), and
//! quarter-turn rotation/flip normalization.

use super::FrameError;
use crate::native_surface::Orient;
use std::fmt;

/// Maximum coded or normalized display dimension supported by Rune video surfaces.
pub const MAX_FRAME_DIMENSION: u32 = 16_384;

/// Clean-aperture crop rectangle in **coded buffer pixels** (before [`Orient`] or
/// [`SampleAspect`] is applied).
///
/// Decoders frequently pad buffers to macroblock multiples (for example `1920x1088` for 1080p
/// H.264/HEVC). Recording the active region in a `CropRect` lets callers expose and render the
/// exact `1920x1080` picture without copying the buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CropRect {
    /// Horizontal origin in coded buffer pixels.
    pub x: u32,
    /// Vertical origin in coded buffer pixels.
    pub y: u32,
    /// Active width in coded buffer pixels (must be `>= 1`).
    pub width: u32,
    /// Active height in coded buffer pixels (must be `>= 1`).
    pub height: u32,
}

impl CropRect {
    /// Creates an explicit crop rectangle at `(x, y)` with size `width x height`.
    #[must_use]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self { x, y, width, height }
    }

    /// Creates a top-left-aligned crop rectangle `(0, 0, width, height)`.
    #[must_use]
    pub const fn from_size(width: u32, height: u32) -> Self {
        Self { x: 0, y: 0, width, height }
    }

    /// Uncropped rectangle covering the entire `coded_size` buffer.
    #[must_use]
    pub const fn full([width, height]: [u32; 2]) -> Self {
        Self { x: 0, y: 0, width, height }
    }

    /// Creates a crop rectangle by trimming `(left, top, right, bottom)` pixels from `coded_size`
    /// (matching H.264/HEVC conformance crop offsets).
    pub fn from_insets(
        coded_size: [u32; 2],
        left: u32,
        top: u32,
        right: u32,
        bottom: u32,
    ) -> Result<Self, FrameError> {
        validate_coded_size(coded_size)?;
        let horiz = left.checked_add(right);
        let vert = top.checked_add(bottom);
        let Some((Some(h_trim), Some(v_trim))) = Some((horiz, vert)) else {
            return Err(FrameError::InvalidCrop {
                crop: Self::new(left, top, 0, 0),
                coded_size,
            });
        };
        let width = coded_size[0].saturating_sub(h_trim);
        let height = coded_size[1].saturating_sub(v_trim);
        let crop = Self { x: left, y: top, width, height };
        if h_trim >= coded_size[0] || v_trim >= coded_size[1] {
            return Err(FrameError::InvalidCrop { crop, coded_size });
        }
        crop.validate_within(coded_size)?;
        Ok(crop)
    }

    /// Origin `[x, y]` in coded buffer pixels.
    #[must_use]
    pub const fn origin(self) -> [u32; 2] {
        [self.x, self.y]
    }

    /// Active dimensions `[width, height]` in coded buffer pixels before SAR or rotation.
    #[must_use]
    pub const fn size(self) -> [u32; 2] {
        [self.width, self.height]
    }

    /// Returns `true` when this rectangle covers the entire `coded_size` buffer without trimming.
    #[must_use]
    pub const fn is_full(self, coded_size: [u32; 2]) -> bool {
        self.x == 0 && self.y == 0 && self.width == coded_size[0] && self.height == coded_size[1]
    }

    /// Validates that `self` has non-zero dimensions and fits strictly within `coded_size`.
    pub const fn validate_within(self, coded_size: [u32; 2]) -> Result<(), FrameError> {
        if self.width == 0 || self.height == 0 {
            return Err(FrameError::InvalidCrop { crop: self, coded_size });
        }
        let Some(right) = self.x.checked_add(self.width) else {
            return Err(FrameError::InvalidCrop { crop: self, coded_size });
        };
        let Some(bottom) = self.y.checked_add(self.height) else {
            return Err(FrameError::InvalidCrop { crop: self, coded_size });
        };
        if right > coded_size[0] || bottom > coded_size[1] {
            return Err(FrameError::InvalidCrop { crop: self, coded_size });
        }
        Ok(())
    }
}

/// Reduced rational sample aspect ratio (`num : den`) describing the physical width-to-height
/// ratio of a single coded pixel before rotation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SampleAspect {
    num: u32,
    den: u32,
}

impl Default for SampleAspect {
    fn default() -> Self {
        Self::SQUARE
    }
}

impl fmt::Display for SampleAspect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.num, self.den)
    }
}

impl SampleAspect {
    /// Square pixels (`1:1`).
    pub const SQUARE: Self = Self { num: 1, den: 1 };

    /// Creates a reduced sample aspect ratio `num : den`, rejecting zero components.
    pub const fn new(num: u32, den: u32) -> Result<Self, FrameError> {
        if num == 0 || den == 0 {
            return Err(FrameError::InvalidSampleAspect { num, den });
        }
        let g = gcd_u32(num, den);
        Ok(Self { num: num / g, den: den / g })
    }

    /// Reduced numerator (`>= 1`).
    #[must_use]
    pub const fn num(self) -> u32 {
        self.num
    }

    /// Reduced denominator (`>= 1`).
    #[must_use]
    pub const fn den(self) -> u32 {
        self.den
    }

    /// Returns `true` when pixels are square (`1:1`).
    #[must_use]
    pub const fn is_square(self) -> bool {
        self.num == 1 && self.den == 1
    }

    /// Exact ratio as `f64` (`num as f64 / den as f64`).
    #[must_use]
    pub fn as_f64(self) -> f64 {
        f64::from(self.num) / f64::from(self.den)
    }

    /// Exact ratio as `f32`.
    #[must_use]
    pub fn as_f32(self) -> f32 {
        self.as_f64() as f32
    }

    /// Computes unrotated display dimensions `[display_w, display_h]` by applying this pixel
    /// aspect ratio horizontally (`round(width * num / den) x height`), matching WebCodecs,
    /// FFmpeg, and QuickTime clean-aperture sizing (`1440x1080 @ 4:3 -> 1920x1080`,
    /// `720x480 @ 8:9 -> 640x480`).
    #[must_use]
    pub const fn apply_to_size(self, [width, height]: [u32; 2]) -> [u32; 2] {
        if self.num == self.den {
            return [width, height];
        }
        let num = (width as u128) * (self.num as u128);
        let den = self.den as u128;
        let rounded = (num * 2 + den) / (den * 2);
        let clamped = if rounded == 0 {
            1
        } else if rounded > MAX_FRAME_DIMENSION as u128 {
            MAX_FRAME_DIMENSION as u128
        } else {
            rounded
        };
        [clamped as u32, height]
    }
}

/// Clockwise quarter-turn display rotation applied to a coded video buffer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Rotation {
    /// Upright (`0°`).
    #[default]
    Deg0,
    /// `90°` clockwise.
    Deg90,
    /// `180°`.
    Deg180,
    /// `270°` clockwise (`90°` counter-clockwise).
    Deg270,
}

impl Rotation {
    /// Normalizes any clockwise multiple of `90°` (including negative and `>= 360°` angles) into
    /// a [`Rotation`]. Returns `None` for non-right-angle values.
    #[must_use]
    pub const fn from_degrees_cw(degrees: i32) -> Option<Self> {
        if degrees % 90 != 0 {
            return None;
        }
        match degrees.rem_euclid(360) {
            0 => Some(Self::Deg0),
            90 => Some(Self::Deg90),
            180 => Some(Self::Deg180),
            270 => Some(Self::Deg270),
            _ => None,
        }
    }

    /// Normalizes a counter-clockwise multiple of `90°` (such as FFmpeg `AVDisplayMatrix`
    /// rotation metadata) into a clockwise [`Rotation`].
    #[must_use]
    pub const fn from_degrees_ccw(degrees_ccw: i32) -> Option<Self> {
        match degrees_ccw.checked_neg() {
            Some(cw) => Self::from_degrees_cw(cw),
            None => None,
        }
    }

    /// Clockwise rotation angle in degrees (`0`, `90`, `180`, or `270`).
    #[must_use]
    pub const fn degrees_cw(self) -> u16 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 90,
            Self::Deg180 => 180,
            Self::Deg270 => 270,
        }
    }

    /// Returns `true` when this rotation swaps width and height (`90°` or `270°`).
    #[must_use]
    pub const fn swaps_axes(self) -> bool {
        matches!(self, Self::Deg90 | Self::Deg270)
    }

    /// Converts this rotation to the corresponding [`Orient`] sampling matrix.
    #[must_use]
    pub const fn to_orient(self) -> Orient {
        match self {
            Self::Deg0 => Orient::UP,
            Self::Deg90 => Orient::ROTATE_90_CW,
            Self::Deg180 => Orient::ROTATE_180,
            Self::Deg270 => Orient::ROTATE_270_CW,
        }
    }

    /// Combines this rotation with an upright-space [`Flip`] into a single normalized [`Orient`].
    #[must_use]
    pub const fn with_flip(self, flip: Flip) -> Orient {
        self.to_orient().then(flip.to_orient())
    }
}

/// Mirroring applied in upright display space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Flip {
    /// No mirroring.
    #[default]
    None,
    /// Horizontal mirror (left <-> right).
    Horizontal,
    /// Vertical flip (top <-> bottom).
    Vertical,
    /// Both axes flipped (equivalent to a `180°` rotation).
    Both,
}

impl Flip {
    /// Converts this flip into its [`Orient`] sampling matrix.
    #[must_use]
    pub const fn to_orient(self) -> Orient {
        match self {
            Self::None => Orient::UP,
            Self::Horizontal => Orient::FLIP_H,
            Self::Vertical => Orient::FLIP_V,
            Self::Both => Orient::ROTATE_180,
        }
    }
}

const fn clamp_i8(v: i16) -> i8 {
    if v < i8::MIN as i16 {
        i8::MIN
    } else if v > i8::MAX as i16 {
        i8::MAX
    } else {
        v as i8
    }
}

impl Orient {
    /// Composes `self` followed by `next` in upright image space, returning a single normalized
    /// quarter-turn/flip [`Orient`].
    ///
    /// Because `Orient` maps centred upright coordinates back to centred buffer coordinates
    /// (`buffer = M * upright`), applying `self` first and `next` second equals `self * next`.
    /// Entries are widened to `i16` and clamped to `[i8::MIN, i8::MAX]` so valid `D4` matrices stay
    /// exact while arbitrary `[i8; 4]` literals cannot overflow.
    #[must_use]
    pub const fn then(self, next: Self) -> Self {
        let [a0, a1, a2, a3] = self.0;
        let [b0, b1, b2, b3] = next.0;
        let (a0, a1, a2, a3) = (a0 as i16, a1 as i16, a2 as i16, a3 as i16);
        let (b0, b1, b2, b3) = (b0 as i16, b1 as i16, b2 as i16, b3 as i16);
        Self([
            clamp_i8((a0 * b0).saturating_add(a1 * b2)),
            clamp_i8((a0 * b1).saturating_add(a1 * b3)),
            clamp_i8((a2 * b0).saturating_add(a3 * b2)),
            clamp_i8((a2 * b1).saturating_add(a3 * b3)),
        ])
    }

    /// Inverse orientation (transpose of this orthogonal signed permutation matrix).
    #[must_use]
    pub const fn inverse(self) -> Self {
        let [m0, m1, m2, m3] = self.0;
        Self([m0, m2, m1, m3])
    }

    /// Builds a normalized [`Orient`] from a clockwise [`Rotation`] and upright-space [`Flip`].
    #[must_use]
    pub const fn from_rotation_flip(rotation: Rotation, flip: Flip) -> Self {
        rotation.with_flip(flip)
    }

    /// Normalizes a standard EXIF/TIFF orientation tag (`1..=8`) into an [`Orient`].
    #[must_use]
    pub const fn from_exif(orientation: u8) -> Option<Self> {
        match orientation {
            1 => Some(Self::UP),
            2 => Some(Self::FLIP_H),
            3 => Some(Self::ROTATE_180),
            4 => Some(Self::FLIP_V),
            5 => Some(Self::TRANSPOSE),
            6 => Some(Self::ROTATE_90_CW),
            7 => Some(Self::TRANSVERSE),
            8 => Some(Self::ROTATE_270_CW),
            _ => None,
        }
    }

    /// Decomposes any valid [`Orient`] into its canonical `(Rotation, flip_horizontal)` pair
    /// satisfying `rotation.with_flip(if flip_h { Flip::Horizontal } else { Flip::None }) == self`.
    /// Invalid matrices fall back to `(Rotation::Deg0, false)`.
    #[must_use]
    pub const fn decompose(self) -> (Rotation, bool) {
        match self {
            Self::UP => (Rotation::Deg0, false),
            Self::ROTATE_90_CW => (Rotation::Deg90, false),
            Self::ROTATE_180 => (Rotation::Deg180, false),
            Self::ROTATE_270_CW => (Rotation::Deg270, false),
            Self::FLIP_H => (Rotation::Deg0, true),
            Self::TRANSPOSE => (Rotation::Deg90, true),
            Self::FLIP_V => (Rotation::Deg180, true),
            Self::TRANSVERSE => (Rotation::Deg270, true),
            _ => (Rotation::Deg0, false),
        }
    }
}

/// Validated, normalized display metadata for a video frame.
///
/// Captures the coded buffer dimensions, active clean-aperture [`CropRect`], pixel
/// [`SampleAspect`], and canonical [`Orient`] once at frame creation/import so every reader and
/// renderer uses consistent upright `display_width` / `display_height` without copying pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DisplayGeometry {
    coded_size: [u32; 2],
    crop: CropRect,
    sar: SampleAspect,
    orient: Orient,
}

impl DisplayGeometry {
    /// Creates uncropped, square-pixel, upright display geometry for `coded_size`.
    pub fn from_coded(coded_size: [u32; 2]) -> Result<Self, FrameError> {
        validate_coded_size(coded_size)?;
        Ok(Self {
            coded_size,
            crop: CropRect::full(coded_size),
            sar: SampleAspect::SQUARE,
            orient: Orient::UP,
        })
    }

    /// Creates fully specified display geometry, validating `coded_size`, `crop`, and `orient`.
    pub fn new(
        coded_size: [u32; 2],
        crop: CropRect,
        sar: SampleAspect,
        orient: Orient,
    ) -> Result<Self, FrameError> {
        validate_coded_size(coded_size)?;
        crop.validate_within(coded_size)?;
        if !orient.is_valid() {
            return Err(FrameError::InvalidOrient(orient));
        }
        Ok(Self { coded_size, crop, sar, orient })
    }

    /// Fast unchecked constructor for internal `NativeSurface` push paths that already validated
    /// `coded_size` and `orient`.
    pub(crate) const fn uncropped_unchecked(coded_size: [u32; 2], orient: Orient) -> Self {
        Self {
            coded_size,
            crop: CropRect::full(coded_size),
            sar: SampleAspect::SQUARE,
            orient,
        }
    }

    /// Returns a copy with `crop` validated against [`Self::coded_size`].
    pub fn with_crop(mut self, crop: CropRect) -> Result<Self, FrameError> {
        crop.validate_within(self.coded_size)?;
        self.crop = crop;
        Ok(self)
    }

    /// Returns a copy trimmed by `(left, top, right, bottom)` pixels from [`Self::coded_size`].
    pub fn with_crop_insets(
        mut self,
        left: u32,
        top: u32,
        right: u32,
        bottom: u32,
    ) -> Result<Self, FrameError> {
        self.crop = CropRect::from_insets(self.coded_size, left, top, right, bottom)?;
        Ok(self)
    }

    /// Returns a copy with pixel aspect ratio `sar`.
    #[must_use]
    pub const fn with_sar(mut self, sar: SampleAspect) -> Self {
        self.sar = sar;
        self
    }

    /// Returns a copy with explicit validated [`Orient`].
    pub const fn with_orient(mut self, orient: Orient) -> Result<Self, FrameError> {
        if !orient.is_valid() {
            return Err(FrameError::InvalidOrient(orient));
        }
        self.orient = orient;
        Ok(self)
    }

    /// Returns a copy with clockwise [`Rotation`] and no flip.
    #[must_use]
    pub const fn with_rotation(mut self, rotation: Rotation) -> Self {
        self.orient = rotation.to_orient();
        self
    }

    /// Returns a copy with normalized clockwise [`Rotation`] and upright-space [`Flip`].
    #[must_use]
    pub const fn with_rotation_and_flip(mut self, rotation: Rotation, flip: Flip) -> Self {
        self.orient = rotation.with_flip(flip);
        self
    }

    /// Returns a copy normalizing a 2x2 container display matrix (`a, b, c, d`, e.g. QuickTime
    /// `tkhd` / AVFoundation `preferredTransform`).
    #[must_use]
    pub fn with_transform(mut self, a: f64, b: f64, c: f64, d: f64) -> Self {
        self.orient = Orient::from_transform(a, b, c, d);
        self
    }

    /// Composes an additional upright-space `orient` onto the current orientation once.
    pub const fn compose_orient(mut self, next: Orient) -> Result<Self, FrameError> {
        if !next.is_valid() {
            return Err(FrameError::InvalidOrient(next));
        }
        self.orient = self.orient.then(next);
        Ok(self)
    }

    /// Raw coded buffer dimensions `[width, height]` before crop, SAR, or rotation.
    #[must_use]
    pub const fn coded_size(&self) -> [u32; 2] {
        self.coded_size
    }

    /// Raw coded buffer width in pixels.
    #[must_use]
    pub const fn coded_width(&self) -> u32 {
        self.coded_size[0]
    }

    /// Raw coded buffer height in pixels.
    #[must_use]
    pub const fn coded_height(&self) -> u32 {
        self.coded_size[1]
    }

    /// Active clean-aperture crop rectangle in coded buffer coordinates.
    #[must_use]
    pub const fn crop(&self) -> CropRect {
        self.crop
    }

    /// Returns `true` when [`Self::crop`] trims any pixels from [`Self::coded_size`].
    #[must_use]
    pub const fn is_cropped(&self) -> bool {
        !self.crop.is_full(self.coded_size)
    }

    /// Sample aspect ratio (`num : den`).
    #[must_use]
    pub const fn sample_aspect(&self) -> SampleAspect {
        self.sar
    }

    /// Normalized quarter-turn rotation/flip sampling matrix.
    #[must_use]
    pub const fn orient(&self) -> Orient {
        self.orient
    }

    /// Canonical clockwise rotation extracted from [`Self::orient`].
    #[must_use]
    pub const fn rotation(&self) -> Rotation {
        self.orient.decompose().0
    }

    /// Whether [`Self::orient`] includes an upright horizontal reflection after [`Self::rotation`].
    #[must_use]
    pub const fn is_flipped_horizontal(&self) -> bool {
        self.orient.decompose().1
    }

    /// Display dimensions `[width, height]` after [`Self::crop`] and [`Self::sample_aspect`],
    /// before [`Self::orient`] swaps axes.
    #[must_use]
    pub const fn unrotated_display_size(&self) -> [u32; 2] {
        self.sar.apply_to_size(self.crop.size())
    }

    /// Final upright display dimensions `[display_width, display_height]` with crop, SAR, and
    /// rotation applied.
    #[must_use]
    pub const fn display_size(&self) -> [u32; 2] {
        self.orient.upright(self.unrotated_display_size())
    }

    /// Final upright display width in pixels.
    #[must_use]
    pub const fn display_width(&self) -> u32 {
        self.display_size()[0]
    }

    /// Final upright display height in pixels.
    #[must_use]
    pub const fn display_height(&self) -> u32 {
        self.display_size()[1]
    }

    /// Exact upright display aspect ratio (`display_width / display_height`) computed directly
    /// from crop dimensions, rational SAR, and axis swap without integer rounding error.
    #[must_use]
    pub fn display_aspect(&self) -> f64 {
        let w = f64::from(self.crop.width) * f64::from(self.sar.num());
        let h = f64::from(self.crop.height) * f64::from(self.sar.den());
        if self.orient.swaps() { h / w } else { w / h }
    }

    /// Normalized UV rectangle `[u0, v0, u_scale, v_scale]` inside the coded buffer.
    #[must_use]
    pub fn crop_uv_rect(&self) -> [f32; 4] {
        let cw = self.coded_size[0] as f64;
        let ch = self.coded_size[1] as f64;
        [
            (f64::from(self.crop.x) / cw) as f32,
            (f64::from(self.crop.y) / ch) as f32,
            (f64::from(self.crop.width) / cw) as f32,
            (f64::from(self.crop.height) / ch) as f32,
        ]
    }

    /// Buffer-space crop rectangle `[x, y, width, height]` as `f32` for shader uniforms.
    #[must_use]
    pub const fn crop_pixel_rect(&self) -> [f32; 4] {
        [
            self.crop.x as f32,
            self.crop.y as f32,
            self.crop.width as f32,
            self.crop.height as f32,
        ]
    }
}

pub(crate) const fn validate_coded_size(size: [u32; 2]) -> Result<(), FrameError> {
    if size[0] == 0
        || size[1] == 0
        || size[0] > MAX_FRAME_DIMENSION
        || size[1] > MAX_FRAME_DIMENSION
    {
        return Err(FrameError::InvalidCodedSize(size));
    }
    Ok(())
}

const fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}