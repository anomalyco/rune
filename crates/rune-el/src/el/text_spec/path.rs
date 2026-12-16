//! Declarative text-on-a-path configuration (`TextPath`, `TextAnchor`) for [`El::text_path`].

use super::TextSpec;

#[inline]
fn norm_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

/// Alignment of text along a [`TextPath`] relative to its resolved start offset, matching SVG 2
/// `text-anchor`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextAnchor {
    /// The start of the shaped text sits at the start offset (default).
    #[default]
    Start = 0,
    /// The horizontal advance midpoint of the shaped text sits at the start offset.
    Middle = 1,
    /// The end of the shaped text sits at the start offset.
    End = 2,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum StartOffset {
    Points(f32),
    Fraction(f32),
}

impl StartOffset {
    #[inline]
    fn eq_bits(self, other: Self) -> bool {
        match (self, other) {
            (Self::Points(a), Self::Points(b)) | (Self::Fraction(a), Self::Fraction(b)) => {
                a.to_bits() == b.to_bits()
            }
            _ => false,
        }
    }

    #[inline]
    fn hash_bits(self) -> (u8, u32) {
        match self {
            Self::Points(v) => (0, v.to_bits()),
            Self::Fraction(v) => (1, v.to_bits()),
        }
    }
}

/// Configuration for laying out single-line, non-selectable text along a [`Path`](crate::Path)
/// via [`El::text_path`](crate::El::text_path).
///
/// Follows SVG 2 `<textPath>` semantics: each shaped cluster is placed by its horizontal advance
/// midpoint along the path, rotated to the path's forward tangent, and clipped when its midpoint
/// falls outside `0.0..=path_length`.
///
/// ```
/// use std::f32::consts::FRAC_PI_4;
/// use rune::{TextAnchor, TextPath, text};
///
/// let label = text("2026-12-10").text_path(
///     TextPath::arc([100.0, 100.0], 80.0, -3.0 * FRAC_PI_4, -FRAC_PI_4)
///         .anchor(TextAnchor::Middle)
///         .start_offset_frac(0.5),
/// );
/// let _ = label;
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct TextPath {
    #[doc(hidden)] pub path: crate::Path,
    pub anchor: TextAnchor,
    start_offset: StartOffset,
    #[doc(hidden)] pub baseline_offset: f32,
    pub view_box: Option<[f32; 2]>,
}

impl TextPath {
    /// Creates a `TextPath` following `path` with [`TextAnchor::Start`], zero start offset, and
    /// zero baseline offset.
    pub fn new(path: crate::Path) -> Self {
        Self {
            path,
            anchor: TextAnchor::Start,
            start_offset: StartOffset::Points(0.0),
            baseline_offset: 0.0,
            view_box: None,
        }
    }

    /// Shorthand for `TextPath::new(Path::arc(center, radius, start_angle, end_angle))`.
    ///
    /// Angles are in radians (`+x = 0`, increasing clockwise toward `+y`), sweeping from
    /// `start_angle` to `end_angle` in either direction.
    pub fn arc(center: [f32; 2], radius: f32, start_angle: f32, end_angle: f32) -> Self {
        Self::new(crate::Path::arc(center, radius, start_angle, end_angle))
    }

    /// Sets how the text aligns relative to the start offset ([`TextAnchor::Start`],
    /// [`TextAnchor::Middle`], or [`TextAnchor::End`]).
    #[inline]
    pub fn anchor(mut self, anchor: TextAnchor) -> Self {
        self.anchor = anchor;
        self
    }

    /// Sets the starting distance along the path in logical points (default `0.0`).
    ///
    /// Negative offsets are permitted; clusters whose midpoint lands before `0.0` or past the
    /// path's end are clipped. Non-finite values reset to `0.0`.
    #[inline]
    pub fn start_offset(mut self, points: f32) -> Self {
        self.start_offset = StartOffset::Points(if points.is_finite() {
            norm_zero(points)
        } else {
            0.0
        });
        self
    }

    /// Sets the starting position along the path as a fraction of its total arc length (`0.0` =
    /// start, `0.5` = midpoint, `1.0` = end). Non-finite values reset to `0.0`.
    #[inline]
    pub fn start_offset_frac(mut self, frac: f32) -> Self {
        self.start_offset = StartOffset::Fraction(if frac.is_finite() {
            norm_zero(frac)
        } else {
            0.0
        });
        self
    }

    /// Shifts glyph baselines perpendicularly in logical points along the path's right-hand
    /// normal `(-tangent.y, tangent.x)` (downward `+y` on a left-to-right horizontal path;
    /// negative values lift the baseline above the path / outward on a clockwise arc). Non-finite
    /// values reset to `0.0`.
    #[inline]
    pub fn baseline_offset(mut self, points: f32) -> Self {
        self.baseline_offset = if points.is_finite() { norm_zero(points) } else { 0.0 };
        self
    }

    /// Treats path coordinates as spanning `width × height` and stretches them to the element's
    /// content box, matching [`Shape::view_box`](crate::Shape::view_box). Non-positive or
    /// non-finite dimensions clear `view_box`.
    #[inline]
    pub fn view_box(mut self, width: f32, height: f32) -> Self {
        self.view_box = (width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0)
            .then_some([width, height]);
        self
    }

    /// The underlying [`Path`](crate::Path).
    #[inline]
    pub fn path(&self) -> &crate::Path {
        &self.path
    }

    /// The configured [`TextAnchor`].
    #[inline]
    pub const fn text_anchor(&self) -> TextAnchor {
        self.anchor
    }

    /// The configured `view_box` size `[width, height]`, if any.
    #[inline]
    pub const fn view_box_size(&self) -> Option<[f32; 2]> {
        self.view_box
    }

    /// Resolves the arc-length position (device px) of the shaped line's start along a path of
    /// length `path_len_px`, given the line's total advance `text_advance_px` and device-px per
    /// point scale `scale_px_per_pt`.
    #[inline]
    #[doc(hidden)] pub fn resolve_start_px(
        &self,
        path_len_px: f32,
        text_advance_px: f32,
        scale_px_per_pt: f32,
    ) -> f32 {
        let base = match self.start_offset {
            StartOffset::Points(pt) => pt * scale_px_per_pt,
            StartOffset::Fraction(frac) => frac * path_len_px,
        };
        let shift = match self.anchor {
            TextAnchor::Start => 0.0,
            TextAnchor::Middle => -0.5 * text_advance_px,
            TextAnchor::End => -text_advance_px,
        };
        base + shift
    }

    /// Stable 64-bit hash across path geometry and all placement options.
    #[doc(hidden)] pub fn hash_bits(&self) -> u64 {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mix = |h: u64, v: u64| (h.rotate_left(5) ^ v).wrapping_mul(K);
        let (off_tag, off_bits) = self.start_offset.hash_bits();
        let mut h = mix(self.path.hash_bits(), u64::from(self.anchor as u8));
        h = mix(h, u64::from(off_tag) | (u64::from(off_bits) << 8));
        h = mix(h, u64::from(self.baseline_offset.to_bits()));
        if let Some([vw, vh]) = self.view_box {
            h = mix(h, 1);
            h = mix(h, u64::from(vw.to_bits()) | (u64::from(vh.to_bits()) << 32));
        } else {
            h = mix(h, 0);
        }
        h
    }

    /// Exact bitwise equality across path geometry and all placement options.
    #[doc(hidden)] pub fn eq_bits(&self, other: &Self) -> bool {
        self.anchor == other.anchor
            && self.start_offset.eq_bits(other.start_offset)
            && self.baseline_offset.to_bits() == other.baseline_offset.to_bits()
            && match (self.view_box, other.view_box) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    a[0].to_bits() == b[0].to_bits() && a[1].to_bits() == b[1].to_bits()
                }
                _ => false,
            }
            && self.path.eq_bits(&other.path)
    }

    /// Retained heap bytes owned by the backing path.
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.path.retained_bytes()
    }
}

impl TextSpec {
    /// The configured [`TextPath`], if any (`El::text_path`).
    #[inline]
    #[doc(hidden)] pub fn text_path(&self) -> Option<&TextPath> {
        self.cold.get().and_then(|c| c.text_path.as_deref())
    }

    /// Whether this text element lays out along a [`TextPath`].
    #[inline]
    #[doc(hidden)] pub fn has_text_path(&self) -> bool {
        self.text_path().is_some()
    }
}