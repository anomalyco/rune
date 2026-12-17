//! Downscaled thumbnail sizing preserving normalized [`DisplayGeometry`] (clean-aperture crop,
//! non-square sample aspect ratio, and quarter-turn rotation/flip).

use super::ThumbnailStripError;
use crate::frame::DisplayGeometry;

/// Default longest-side cap in pixels for thumbnail strip tiles.
pub const DEFAULT_THUMBNAIL_MAX_SIDE: u32 = 320;

/// Hard maximum width or height for decoded thumbnails, matching `rune_image::MAX_SIDE`.
pub const MAX_THUMBNAIL_DIMENSION: u32 = 8_192;

/// Target sizing constraint applied to a source frame's upright [`DisplayGeometry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ThumbnailSizeMode {
    /// Fit inside `max_width x max_height` while preserving upright display aspect ratio.
    FitBox {
        /// Maximum output width in pixels (`1..=MAX_THUMBNAIL_DIMENSION`).
        max_width: u32,
        /// Maximum output height in pixels (`1..=MAX_THUMBNAIL_DIMENSION`).
        max_height: u32,
    },
    /// Filmstrip mode: target a uniform tile `height`, deriving width from the upright display
    /// aspect ratio and clamping to `max_width` (reducing height proportionally if needed).
    FixedHeight {
        /// Desired tile height in pixels (`1..=MAX_THUMBNAIL_DIMENSION`).
        height: u32,
        /// Maximum allowed tile width in pixels (`1..=MAX_THUMBNAIL_DIMENSION`).
        max_width: u32,
    },
    /// Contact-sheet / take-grid mode: target a uniform tile `width`, deriving height from the
    /// upright display aspect ratio and clamping to `max_height` (reducing width proportionally
    /// if needed).
    FixedWidth {
        /// Desired tile width in pixels (`1..=MAX_THUMBNAIL_DIMENSION`).
        width: u32,
        /// Maximum allowed tile height in pixels (`1..=MAX_THUMBNAIL_DIMENSION`).
        max_height: u32,
    },
}

/// Configuration controlling how a source video frame is scaled down for thumbnail strips.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ThumbnailSizeSpec {
    /// Sizing strategy applied in upright display space.
    pub mode: ThumbnailSizeMode,
    /// When `false` (the default), frames smaller than the target box are never upscaled.
    pub allow_upscale: bool,
    /// When `true`, round resolved dimensions to even pixel counts (`>= 2` when bounds permit)
    /// for 4:2:0/hardware scaler compatibility.
    pub even_dimensions: bool,
}

impl Default for ThumbnailSizeSpec {
    fn default() -> Self {
        Self::fit_square(DEFAULT_THUMBNAIL_MAX_SIDE)
    }
}

impl ThumbnailSizeSpec {
    /// Fits the upright frame inside a `max_side x max_side` square without upscaling.
    #[must_use]
    pub const fn fit_square(max_side: u32) -> Self {
        Self::fit_box(max_side, max_side)
    }

    /// Fits the upright frame inside `max_width x max_height` without upscaling.
    #[must_use]
    pub const fn fit_box(max_width: u32, max_height: u32) -> Self {
        Self {
            mode: ThumbnailSizeMode::FitBox { max_width, max_height },
            allow_upscale: false,
            even_dimensions: false,
        }
    }

    /// Targets a uniform filmstrip `height` with width capped at `max_width`.
    #[must_use]
    pub const fn fixed_height(height: u32, max_width: u32) -> Self {
        Self {
            mode: ThumbnailSizeMode::FixedHeight { height, max_width },
            allow_upscale: false,
            even_dimensions: false,
        }
    }

    /// Targets a uniform grid-tile `width` with height capped at `max_height`.
    #[must_use]
    pub const fn fixed_width(width: u32, max_height: u32) -> Self {
        Self {
            mode: ThumbnailSizeMode::FixedWidth { width, max_height },
            allow_upscale: false,
            even_dimensions: false,
        }
    }

    /// Enables or disables upscaling when the source frame is smaller than the target bounds.
    #[must_use]
    pub const fn with_allow_upscale(mut self, allow_upscale: bool) -> Self {
        self.allow_upscale = allow_upscale;
        self
    }

    /// Enables or disables rounding resolved dimensions to even pixel counts.
    #[must_use]
    pub const fn with_even_dimensions(mut self, even_dimensions: bool) -> Self {
        self.even_dimensions = even_dimensions;
        self
    }

    /// Validates that all configured dimensions lie within `1..=MAX_THUMBNAIL_DIMENSION`.
    pub const fn validate(self) -> Result<(), ThumbnailStripError> {
        let [w, h] = match self.mode {
            ThumbnailSizeMode::FitBox { max_width, max_height } => [max_width, max_height],
            ThumbnailSizeMode::FixedHeight { height, max_width } => [max_width, height],
            ThumbnailSizeMode::FixedWidth { width, max_height } => [width, max_height],
        };
        if w == 0 || h == 0 || w > MAX_THUMBNAIL_DIMENSION || h > MAX_THUMBNAIL_DIMENSION {
            return Err(ThumbnailStripError::InvalidTargetSize([w, h]));
        }
        Ok(())
    }
}

/// Resolved upright thumbnail output dimensions derived from a source frame's [`DisplayGeometry`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThumbnailLayout {
    /// Final upright thumbnail pixel dimensions `[width, height]`.
    pub output_size: [u32; 2],
    /// Source frame display geometry (coded size, clean-aperture crop, SAR, and orientation).
    pub source_display: DisplayGeometry,
    /// Exact upright display aspect ratio (`display_width / display_height`) of the source frame.
    pub display_aspect: f64,
    /// Effective scale factor relative to the source frame's upright display dimensions.
    pub scale_factor: f64,
}

impl ThumbnailLayout {
    /// Resolved upright thumbnail width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.output_size[0]
    }

    /// Resolved upright thumbnail height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.output_size[1]
    }

    /// Estimated unpacked 8-bit RGBA/BGRA byte footprint (`width * height * 4`).
    #[must_use]
    pub const fn estimated_rgba_bytes(&self) -> u64 {
        (self.output_size[0] as u64)
            .saturating_mul(self.output_size[1] as u64)
            .saturating_mul(4)
    }
}

/// Resolves downscaled upright thumbnail dimensions from `geometry` and `spec`, preserving clean
/// aperture crop, sample aspect ratio (SAR), and quarter-turn rotation/flip.
pub fn resolve_thumbnail_layout(
    geometry: &DisplayGeometry,
    spec: ThumbnailSizeSpec,
) -> Result<ThumbnailLayout, ThumbnailStripError> {
    spec.validate()?;

    let [dw, dh] = geometry.display_size();
    let aspect = geometry.display_aspect();
    if dw == 0 || dh == 0 || !aspect.is_finite() || aspect <= 0.0 {
        return Err(ThumbnailStripError::InvalidTargetSize([dw, dh]));
    }

    let dw_f = f64::from(dw);
    let dh_f = f64::from(dh);

    let (raw_w, raw_h, cap_w, cap_h) = match spec.mode {
        ThumbnailSizeMode::FitBox { max_width, max_height } => {
            let scale_w = f64::from(max_width) / dw_f;
            let scale_h = f64::from(max_height) / dh_f;
            let raw_scale = scale_w.min(scale_h);
            let scale = if spec.allow_upscale { raw_scale } else { raw_scale.min(1.0) };
            if scale_w <= scale_h {
                let w = clamp_dim((dw_f * scale).round(), max_width);
                let h = clamp_dim((f64::from(w) / aspect).round(), max_height);
                (w, h, max_width, max_height)
            } else {
                let h = clamp_dim((dh_f * scale).round(), max_height);
                let w = clamp_dim((f64::from(h) * aspect).round(), max_width);
                (w, h, max_width, max_height)
            }
        }
        ThumbnailSizeMode::FixedHeight { height, max_width } => {
            let target_h = if spec.allow_upscale { height } else { height.min(dh) }.max(1);
            let ideal_w = (f64::from(target_h) * aspect).round();
            if ideal_w <= f64::from(max_width) {
                let w = clamp_dim(ideal_w, max_width);
                (w, target_h, max_width, target_h)
            } else {
                let h = clamp_dim((f64::from(max_width) / aspect).round(), target_h);
                (max_width, h, max_width, target_h)
            }
        }
        ThumbnailSizeMode::FixedWidth { width, max_height } => {
            let target_w = if spec.allow_upscale { width } else { width.min(dw) }.max(1);
            let ideal_h = (f64::from(target_w) / aspect).round();
            if ideal_h <= f64::from(max_height) {
                let h = clamp_dim(ideal_h, max_height);
                (target_w, h, target_w, max_height)
            } else {
                let w = clamp_dim((f64::from(max_height) * aspect).round(), target_w);
                (w, max_height, target_w, max_height)
            }
        }
    };

    let (w, h) = if spec.even_dimensions {
        (align_even(raw_w, cap_w), align_even(raw_h, cap_h))
    } else {
        (raw_w, raw_h)
    };

    let scale_factor = (f64::from(w) / dw_f).min(f64::from(h) / dh_f);
    Ok(ThumbnailLayout {
        output_size: [w, h],
        source_display: *geometry,
        display_aspect: aspect,
        scale_factor,
    })
}

fn clamp_dim(value: f64, max_cap: u32) -> u32 {
    let cap = max_cap.clamp(1, MAX_THUMBNAIL_DIMENSION);
    if !value.is_finite() || value <= 1.0 {
        1
    } else if value >= f64::from(cap) {
        cap
    } else {
        value as u32
    }
}

const fn align_even(dim: u32, cap: u32) -> u32 {
    if cap < 2 {
        return 1;
    }
    let max_even = cap & !1;
    let floored = dim & !1;
    if floored < 2 {
        2
    } else if floored > max_even {
        max_even
    } else {
        floored
    }
}