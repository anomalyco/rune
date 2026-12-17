//! Edge fade configuration for scroll viewports ([`ScrollFade`]).

/// How a scroll viewport's edges fade with the content hidden under them ([`crate::El::scroll_fade`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollFade {
    #[doc(hidden)] pub width: f32,
    pub style: FadeStyle,
}

/// The parts of a [`ScrollFade`] besides its width, kept on the viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct FadeStyle {
    /// The fade is as wide as what's hidden, up to its width, rather than full width at a
    /// strength that follows it.
    #[doc(hidden)] pub feather: bool,
    pub linear: bool,
    /// Optional interior `(position, alpha)` stops in `(0, 1)` for a piecewise-linear ramp
    /// anchored at `(0, 0)` and `(1, 1)` (matching CSS `mask-image: linear-gradient(...)`).
    #[doc(hidden)] pub stops: Option<[(f32, f32); 3]>,
    /// Start fades inset to stuck headers (`sticky_top`) and frozen side groups (`sticky_left` / `sticky_right`).
    #[doc(hidden)] pub below_sticky: bool,
    /// Only the bottom (or right) edge follows the scroll; the other keeps the viewport's clip.
    #[doc(hidden)] pub end_only: bool,
    /// Points hidden at which a strength fade is full; 0 for 15.
    #[doc(hidden)] pub full_at: f32,
    /// Edge Gaussian blur standard deviation in points (`ScrollFade::blur`); `0.0` for no blur.
    #[doc(hidden)] pub blur: f32,
    /// The end edge's own fade (`ScrollFade::with_end`): its width, ramp, full-at and blur.
    #[doc(hidden)] pub end: Option<EndFade>,
}

/// How the end edge (bottom, or right) fades when it differs from the start (`ScrollFade::with_end`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct EndFade {
    pub width: f32,
    #[doc(hidden)] pub linear: bool,
    pub stops: Option<[(f32, f32); 3]>,
    #[doc(hidden)] pub full_at: f32,
    pub blur: f32,
}

impl FadeStyle {
    #[doc(hidden)] pub const SMOOTH: FadeStyle = FadeStyle {
        feather: false,
        linear: false,
        stops: None,
        below_sticky: false,
        end_only: false,
        full_at: 0.0,
        blur: 0.0,
        end: None,
    };

    /// The style and width (points) the edge with `end` set fades by: the end edge's own when
    /// [`ScrollFade::with_end`] gave it one.
    #[doc(hidden)] pub fn edge(self, width: f32, end: bool) -> (FadeStyle, f32) {
        match self.end.filter(|_| end) {
            Some(e) => (
                FadeStyle {
                    linear: e.linear,
                    stops: e.stops,
                    full_at: e.full_at,
                    blur: e.blur,
                    end: None,
                    ..self
                },
                e.width,
            ),
            None => (self, width),
        }
    }

    /// Whether either the start or end edge configures progressive scroll-fade blur.
    #[inline]
    #[doc(hidden)] pub fn has_blur(self) -> bool {
        self.blur > 0.0 || self.end.is_some_and(|e| e.blur > 0.0)
    }

    /// Packs any explicit piecewise-linear stops on this fade or its `end` fade into two exact
    /// 24-bit `f32` integers for `Globals::flags[2..4]` (`1/200` quantization, exact for CSS
    /// quarter/percent stops like `(0.25, 0.16), (0.5, 0.5), (0.75, 0.84)`).
    #[doc(hidden)] pub fn packed_stops(self) -> Option<[f32; 2]> {
        let end_stops = self.end.and_then(|e| e.stops);
        if let (Some(a), Some(b)) = (self.stops, end_stops) {
            debug_assert_eq!(a, b, "ScrollFade::stops supports one explicit stop curve per window; start and end fades differ");
        }
        let [(t1, a1), (t2, a2), (t3, a3)] = self.stops.or(end_stops)?;
        let q = |v: f32| (v.clamp(0.0, 1.0) * 200.0).round() as u32;
        let lo = q(t1) | (q(a1) << 8) | (q(t2) << 16);
        let hi = q(a2) | (q(t3) << 8) | (q(a3) << 16);
        Some([lo as f32, hi as f32])
    }
}

impl ScrollFade {
    /// Each edge fades over `width` points (16-32 reads well) at a strength that follows the
    /// content hidden under it, full once 15 points are hidden: the edge itself shows
    /// `1 - strength`. A viewport at its top (or bottom, or stuck to it) shows that edge hard.
    /// Desktop's search lists fade so (`search-list.tsx`).
    pub fn strength(width: f32) -> Self {
        ScrollFade { width: if width.is_finite() { width.clamp(0.0, 65504.0) } else { 0.0 }, style: FadeStyle::SMOOTH }
    }
    /// Each edge feathers by as much as is hidden under it, up to `max` points, on a linear ramp
    /// from nothing at the edge: CSS `mask-image: linear-gradient(transparent, black
    /// min(max, scrollTop))`, as Desktop's vertical tabs do. It appears and leaves without a jump.
    pub fn feather(max: f32) -> Self {
        ScrollFade { width: if max.is_finite() { max.clamp(0.0, 65504.0) } else { 0.0 }, style: FadeStyle { feather: true, linear: true, ..FadeStyle::SMOOTH } }
    }
    /// A [`Self::strength`] fade is full once `points` are hidden, rather than 15: a small value
    /// shows the whole fade as soon as anything is hidden, as a mask a scroll listener toggles
    /// on and off does (Desktop's projects list).
    pub fn full_at(mut self, points: f32) -> Self {
        self.style.full_at = if points.is_finite() { points.clamp(0.01, 65504.0) } else { 0.0 };
        self
    }
    /// Only the end the content runs on past (the bottom, or the right of a sideways viewport)
    /// follows the scroll; the start keeps the viewport's own [`crate::El::clip_fade`] or
    /// [`crate::El::clip_fade_linear`], such as a fixed fade over a field's top padding.
    pub fn end_only(mut self) -> Self {
        self.style.end_only = true;
        self
    }
    /// Ramps alpha linearly across the fade, as a CSS `linear-gradient` mask does, rather than
    /// on smoothstep.
    pub fn linear(mut self) -> Self {
        self.style.linear = true;
        self.style.stops = None;
        self
    }
    /// Ramps alpha piecewise-linearly through up to three interior `(position, alpha)` stops in
    /// `[0, 1]`, anchored at `(0, 0)` (edge) and `(1, 1)` (full width), matching multi-stop CSS
    /// `mask-image: linear-gradient(...)` masks (such as `[(0.25, 0.16), (0.5, 0.5), (0.75, 0.84)]`).
    ///
    /// Stops are sorted by `position` and must have non-decreasing `alpha` (checked with
    /// `debug_assert!` and clamped monotonically in release builds so partial-strength inversion
    /// stays exact). All explicit-stop fades active in a window share one per-frame stop curve;
    /// distinct stop curves in the same tree trigger a `debug_assert!`.
    pub fn stops(mut self, stops: &[(f32, f32)]) -> Self {
        let mut arr = [(1.0f32, 1.0f32); 3];
        let mut len = 0usize;
        for &(t, a) in stops {
            if t.is_finite() && a.is_finite() {
                arr[len] = (t.clamp(0.0, 1.0), a.clamp(0.0, 1.0));
                len += 1;
                if len == arr.len() {
                    break;
                }
            }
        }
        rune_core::sort::small_sort_unstable_by(&mut arr[..len], |a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.total_cmp(&b.1))
                .is_lt()
        });
        let mut max_a = 0.0f32;
        for pt in &mut arr[..len] {
            debug_assert!(pt.1 >= max_a, "ScrollFade::stops requires non-decreasing alpha (got {} after {max_a})", pt.1);
            max_a = max_a.max(pt.1);
            pt.1 = max_a;
        }
        self.style.linear = false;
        self.style.stops = Some(arr);
        self
    }
    /// Progressively blurs scrolled content across the fade strip with Gaussian `sigma` (points) at
    /// the viewport edge, matching [`crate::El::blur`] and [`crate::El::backdrop_blur`].
    ///
    /// At normalized depth `d` (`0` where the fade ends inside the viewport, `1` at the edge) and
    /// active fade strength `s` (`0..=1`), the effective Gaussian standard deviation is
    /// `sigma * s * d²`. Rows just entering the fade stay sharp and blur smoothly as they approach
    /// the edge; while `s == 0` no strip texture or blur pass is allocated.
    ///
    /// Non-finite or non-positive values clamp to `0.0` (no blur). Each edge keeps its own blur
    /// through [`Self::with_end`]; an end fade without `.blur(..)` does not blur. Under
    /// [`crate::Cx::system_reduced_transparency`], the blur is skipped while the alpha fade still
    /// applies. Scrolled content is isolated per active strip before applying the alpha fade so
    /// translucent viewport fills stay unblurred and zero-alpha stop zones stay clear; any
    /// [`crate::El::backdrop_blur`] inside scrolled rows ends at that strip's isolation boundary.
    /// Sticky elements stay exempt and paint sharp above the strip.
    pub fn blur(mut self, sigma: f32) -> Self {
        if sigma.is_finite() && sigma > 0.0 {
            rune_core::render_used::mark_layer_effects();
            rune_core::render_used::mark_effect_warm();
        }
        self.style.blur = if sigma.is_finite() {
            sigma.clamp(0.0, crate::render::layer_blur::MAX_SIGMA)
        } else {
            0.0
        };
        self
    }
    /// The top fade starts under the [`crate::El::sticky_top`] header stuck at the viewport's top,
    /// for the rows of that header's section (the header's later siblings), at the strength of what
    /// the section hides under the header; a header being pushed away by the next leaves the
    /// rows clear, and the incoming one starts clear. With no header stuck, the viewport's own
    /// top fades. Desktop's palettes fade their sections so (`search-list.css`), drawing the
    /// fade over the rows in the list's surface colour.
    ///
    /// On horizontal scroll viewports, side fades and clips also inset to the inner edge of any
    /// direct [`crate::El::sticky_left`] / [`crate::El::sticky_right`] children stuck at the
    /// viewport's sides (mirroring under [`crate::Direction::Rtl`]) so scrolled siblings fade
    /// beside frozen column groups while the stuck cells keep the viewport's clip and stay unfaded.
    pub fn below_sticky(mut self) -> Self {
        self.style.below_sticky = true;
        self
    }
    /// The end edge (the bottom, or the right of a sideways viewport) fades as `end` does, with
    /// its own width, ramp, strength and blur, while the start keeps this fade: Desktop's model
    /// dialog fades its rows 16 points under a stuck header on an eased curve but 24 points at its
    /// bottom on a linear mask (`search-list.css`). Only `end`'s width, ramp, full-at and blur
    /// count.
    pub fn with_end(mut self, end: ScrollFade) -> Self {
        self.style.end = Some(EndFade {
            width: end.width,
            linear: end.style.linear,
            stops: end.style.stops,
            full_at: end.style.full_at,
            blur: end.style.blur,
        });
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strength_and_feather_clamp_and_zero_non_finite() {
        for (input, want) in [
            (f32::NAN, 0.0),
            (f32::INFINITY, 0.0),
            (f32::NEG_INFINITY, 0.0),
            (-12.0, 0.0),
            (0.0, 0.0),
            (16.0, 16.0),
            (65504.0, 65504.0),
            (100_000.0, 65504.0),
            (f32::MAX, 65504.0),
        ] {
            let s = ScrollFade::strength(input);
            assert_eq!(s.width, want, "strength({input})");
            assert!(!s.style.feather && !s.style.linear);
            let f = ScrollFade::feather(input);
            assert_eq!(f.width, want, "feather({input})");
            assert!(f.style.feather && f.style.linear);
        }
    }

    #[test]
    fn full_at_clamps_finite_and_zeros_non_finite() {
        for (input, want) in [
            (f32::NAN, 0.0),
            (f32::INFINITY, 0.0),
            (f32::NEG_INFINITY, 0.0),
            (-5.0, 0.01),
            (0.0, 0.01),
            (0.001, 0.01),
            (0.01, 0.01),
            (20.0, 20.0),
            (65504.0, 65504.0),
            (99_999.0, 65504.0),
            (f32::MAX, 65504.0),
        ] {
            let f = ScrollFade::strength(16.0).full_at(input);
            assert_eq!(f.style.full_at, want, "full_at({input})");
        }
    }
}