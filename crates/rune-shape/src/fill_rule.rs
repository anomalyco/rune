//! Fill rules and clip-path boolean operations for [`Shape`](super::Shape) and [`Path`](super::Path).

/// Determines which regions of a compound or self-intersecting [`Path`](super::Path) are filled,
/// covering the SVG 2 / CSS `fill-rule` values and Skia's inverse fill types (`SkPathFillType`).
///
/// ```
/// use rune_core::Color;
/// use rune_shape::{FillRule, Path, Shape};
///
/// let ring = Path::new()
///     .move_to([0.0, 0.0]).line_to([40.0, 0.0]).line_to([40.0, 40.0]).line_to([0.0, 40.0]).close()
///     .move_to([10.0, 10.0]).line_to([30.0, 10.0]).line_to([30.0, 30.0]).line_to([10.0, 30.0]).close();
/// let shape = Shape::new().fill_path_with(&ring, FillRule::EvenOdd, Color::WHITE);
/// assert!(!shape.is_empty());
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FillRule {
    /// A point is inside when its signed winding number across all contours is non-zero
    /// (CSS/SVG `nonzero`, Skia `kWinding`, the default).
    #[default]
    NonZero,
    /// A point is inside when a ray from the point crosses an odd number of contour edges
    /// (CSS/SVG `evenodd`, Skia `kEvenOdd`).
    EvenOdd,
    /// Complement of [`Self::NonZero`]: a point is inside when its signed winding number across
    /// all contours is zero (Skia `kInverseWinding`). Fills out to the active clip bounds.
    InverseNonZero,
    /// Complement of [`Self::EvenOdd`]: a point is inside when a ray from the point crosses an
    /// even number of contour edges (Skia `kInverseEvenOdd`). Fills out to the active clip bounds.
    InverseEvenOdd,
}

impl FillRule {
    /// Returns `true` for [`Self::InverseNonZero`] and [`Self::InverseEvenOdd`].
    #[inline]
    pub const fn is_inverse(self) -> bool {
        matches!(self, Self::InverseNonZero | Self::InverseEvenOdd)
    }

    /// Returns `true` for [`Self::EvenOdd`] and [`Self::InverseEvenOdd`].
    #[inline]
    pub const fn is_even_odd(self) -> bool {
        matches!(self, Self::EvenOdd | Self::InverseEvenOdd)
    }

    /// Strips the inverse bit, returning [`Self::NonZero`] or [`Self::EvenOdd`].
    #[inline]
    pub const fn non_inverse(self) -> Self {
        match self {
            Self::NonZero | Self::InverseNonZero => Self::NonZero,
            Self::EvenOdd | Self::InverseEvenOdd => Self::EvenOdd,
        }
    }

    /// Toggles between normal and inverse forms of the same winding rule.
    #[inline]
    pub const fn inverted(self) -> Self {
        match self {
            Self::NonZero => Self::InverseNonZero,
            Self::EvenOdd => Self::InverseEvenOdd,
            Self::InverseNonZero => Self::NonZero,
            Self::InverseEvenOdd => Self::EvenOdd,
        }
    }
}

/// Boolean operation combining an arbitrary clip path with an element's painted content
/// (matching Skia's `SkClipOp`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ClipOp {
    /// Keeps pixels inside the clip path (Skia `kIntersect`).
    #[default]
    Intersect,
    /// Removes pixels inside the clip path, keeping pixels outside (Skia `kDifference`).
    Difference,
}
