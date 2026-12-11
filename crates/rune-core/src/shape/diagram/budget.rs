//! Transform classes, complexity budgets and backend decisions that gate analytic diagram fills.

use std::hash::{Hash, Hasher};

use super::{MAX_RECORD_OFFSET_TEXELS, canonical_f32_bits};

/// Relative tolerance for classifying `[scale_x, scale_y]` as a uniform 2D scale.
const UNIFORM_SCALE_REL_EPS: f32 = 1.0e-4;

/// Transform class under which a diagram path is evaluated.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DiagramPathTransform {
    /// Ordinary 2D translation plus uniform positive device-pixel scale (`device px / unit`).
    Uniform2D { scale: f32 },
    /// Anisotropic or non-positive 2D scaling.
    NonUniform { scale_x: f32, scale_y: f32 },
    /// Direct 2D rotation or skew.
    Rotated,
    /// Perspective or general projective transform.
    Projective,
}

impl DiagramPathTransform {
    /// Classifies axis scales `k = [kx, ky]` and whether direct 2D rotation is active.
    #[inline]
    pub fn from_scale_and_turn(k: [f32; 2], rotated: bool) -> Self {
        if rotated {
            return Self::Rotated;
        }
        let [sx, sy] = k;
        if !sx.is_finite() || !sy.is_finite() || sx <= 0.0 || sy <= 0.0 {
            return Self::NonUniform { scale_x: sx, scale_y: sy };
        }
        let max_k = sx.max(sy);
        if (sx - sy).abs() <= UNIFORM_SCALE_REL_EPS * max_k.max(1.0) {
            Self::Uniform2D { scale: (sx + sy) * 0.5 }
        } else {
            Self::NonUniform { scale_x: sx, scale_y: sy }
        }
    }

    /// Returns the finite positive uniform scale if this transform is [`Self::Uniform2D`].
    #[inline]
    pub fn uniform_scale(self) -> Option<f32> {
        match self {
            Self::Uniform2D { scale } if scale.is_finite() && scale > 0.0 => Some(scale),
            _ => None,
        }
    }
}

/// Explicit complexity, projected-area and outline-store limits governing analytic diagram fills.
///
/// Any shape that exceeds a threshold switches to [`PathBackendChoice::FallbackTriangulated`]
/// before issuing a draw rather than silently truncating curves or starving text outlines.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathBudget {
    /// Maximum monotone quadratic elements permitted inside any single horizontal row band.
    pub max_curves_per_band: usize,
    /// Maximum total non-horizontal monotone quadratic elements across all contours of one path.
    pub max_total_curves: usize,
    /// Maximum projected device-pixel quad area (`(w * scale + 2) * (h * scale + 2)`).
    pub max_projected_area_px: f32,
    /// Maximum `[u32; 4]` texels for a single compiled record (always clamped to `u16::MAX`).
    pub max_record_texels: usize,
    /// Minimum `[u32; 4]` texels kept free inside the shared outline store for text glyphs.
    pub min_store_headroom_texels: usize,
}

impl PathBudget {
    /// Conservative defaults balancing sharp zoomed diagram shapes against bounded worst-case
    /// fragment work and glyph-outline headroom (1 MiB reserved out of the 32 MiB store).
    pub const DEFAULT: Self = Self {
        max_curves_per_band: 24,
        max_total_curves: 256,
        max_projected_area_px: 512.0 * 512.0,
        max_record_texels: 4_096,
        min_store_headroom_texels: 65_536,
    };

    #[inline]
    pub const fn with_max_curves_per_band(mut self, max_curves_per_band: usize) -> Self {
        self.max_curves_per_band = max_curves_per_band;
        self
    }

    #[inline]
    pub const fn with_max_total_curves(mut self, max_total_curves: usize) -> Self {
        self.max_total_curves = max_total_curves;
        self
    }

    #[inline]
    pub const fn with_max_projected_area_px(mut self, max_projected_area_px: f32) -> Self {
        self.max_projected_area_px = max_projected_area_px;
        self
    }

    #[inline]
    pub const fn with_max_record_texels(mut self, max_record_texels: usize) -> Self {
        self.max_record_texels = max_record_texels;
        self
    }

    #[inline]
    pub const fn with_min_store_headroom_texels(mut self, min_store_headroom_texels: usize) -> Self {
        self.min_store_headroom_texels = min_store_headroom_texels;
        self
    }

    /// Effective per-record texel limit, always bounded by the 16-bit local offset ceiling.
    #[inline]
    pub const fn effective_max_record_texels(&self) -> usize {
        if self.max_record_texels < MAX_RECORD_OFFSET_TEXELS {
            self.max_record_texels
        } else {
            MAX_RECORD_OFFSET_TEXELS
        }
    }
}

impl Default for PathBudget {
    #[inline]
    fn default() -> Self { Self::DEFAULT }
}

impl Hash for PathBudget {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.max_curves_per_band.hash(state);
        self.max_total_curves.hash(state);
        canonical_f32_bits(self.max_projected_area_px).hash(state);
        self.max_record_texels.hash(state);
        self.min_store_headroom_texels.hash(state);
    }
}

/// Explicit reason a diagram path chose [`PathBackendChoice::FallbackTriangulated`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PathFallbackReason {
    /// No drawable contour segments or zero enclosed area.
    EmptyPath,
    /// A coordinate or curve approximation tolerance was non-finite (or tolerance was `<= 0`).
    NonFiniteGeometry,
    /// [`FillRule::EvenOdd`](super::FillRule::EvenOdd) is unsupported by signed-winding box integration.
    UnsupportedFillRule,
    /// A subpath lacked an explicit [`PathCommand::Close`](super::PathCommand::Close) or drew before a `MoveTo`.
    OpenContour,
    /// Stroked contours require cap, join or dash expansion outside the solid-fill kernel.
    StrokedPath,
    /// Non-solid paint server (gradient or pattern).
    UnsupportedPaint,
    /// Path requires a clip stack or mask evaluation beyond simple instance clipping.
    UnsupportedClipOrMask,
    /// Non-antialiased crisp fill requested; analytic box coverage is always antialiased.
    AliasedFillRequested,
    /// Transform is rotated, skewed, non-uniformly scaled, non-positive or projective.
    NonUniformOrProjectiveTransform,
    /// Contour edges intersect, retrace or pinch at a non-adjacent vertex.
    SelfIntersecting,
    /// Non-horizontal monotone curve count exceeded [`PathBudget::max_total_curves`].
    TotalCurveBudgetExceeded,
    /// At least one row band exceeded [`PathBudget::max_curves_per_band`].
    BandCurveBudgetExceeded,
    /// Projected device-pixel quad area exceeded [`PathBudget::max_projected_area_px`].
    ProjectedAreaBudgetExceeded,
    /// Compiled record exceeded [`MAX_RECORD_OFFSET_TEXELS`] or [`PathBudget::max_record_texels`].
    RecordOffsetOverflow,
    /// Shared outline store lacks room after reserving [`PathBudget::min_store_headroom_texels`].
    OutlineStoreCapacity,
    /// Renderer reported outlines unavailable or no outline store was attached to this pass.
    OutlinesUnavailable,
}

/// Selected rendering backend for a resolved diagram path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PathBackendChoice {
    /// Draw with a single banded quadratic Bézier outline instance (box-filtered coverage).
    AnalyticFill,
    /// Route to the triangulated `Shape` pipeline (or caller's raster fallback) before draw.
    FallbackTriangulated(PathFallbackReason),
}

impl PathBackendChoice {
    /// Whether this decision selected [`Self::AnalyticFill`].
    #[inline]
    pub const fn is_analytic(self) -> bool { matches!(self, Self::AnalyticFill) }

    /// Returns the typed fallback reason when [`Self::FallbackTriangulated`] was chosen.
    #[inline]
    pub const fn fallback_reason(self) -> Option<PathFallbackReason> {
        match self {
            Self::AnalyticFill => None,
            Self::FallbackTriangulated(reason) => Some(reason),
        }
    }
}
