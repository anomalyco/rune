//! Pure edge-rounding, quantization, and resting-parent math shared between staying runtime
//! modules and the paint-time pixel-snapping engine.

#![forbid(unsafe_code)]

/// How far a gliding box's top (device px) sits below its nearest whole pixel: its glyphs lay
/// out from that pixel (moved by the fraction its resting box sits off the grid, as at rest) and
/// move down by this ([`crate::text::TextSystem::set_glide`]), so they keep their place against
/// the box instead of stepping a pixel at a time, and its last frame lays out as rest does.
#[doc(hidden)] pub fn text_glide(top: f32) -> f32 {
    let g = top - top.round();
    if g.abs() < 1.0 / 64.0 { 0.0 } else { g }
}

/// A box's edges (device px, less its rigid translation): `exact`, and `at` where it draws them.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Rest {
    #[doc(hidden)] pub exact: [f32; 4],
    #[doc(hidden)] pub at: [f32; 4],
}

/// A box's edges where it comes to rest, which its children centre against, where it is now,
/// which a child that starts to glide measures the correction it drew with against, and how
/// much of each edge's glide is left.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Parent {
    #[doc(hidden)] pub rest: Rest,
    #[doc(hidden)] pub now: Rest,
    #[doc(hidden)] pub left: [f32; 4],
}

impl Parent {
    /// Resting exact and snapped edges for child centre-snapping.
    #[inline]
    #[doc(hidden)] pub fn rest(&self) -> Rest {
        self.rest
    }

    /// How far its exact resting top-left sits from where it rests snapped (device px), `rigid`
    /// as it was snapped with: where a text inside lays out from, at rest and through a glide alike.
    #[doc(hidden)] pub fn exact_off(&self, rigid: [f32; 2]) -> [f32; 2] {
        core::array::from_fn(|a| self.rest.exact[a] + rigid[a] - self.rest.at[a] - round(rigid[a]))
    }

    /// Whether any edge of this parent is still gliding.
    #[inline]
    #[doc(hidden)] pub fn left_moving(&self) -> bool {
        self.left != [0.0; 4]
    }

    /// Shifts a non-gliding parent's exact and snapped horizontal edges by `(ddx_px, shift_x)`.
    #[inline]
    #[doc(hidden)] pub fn translate_rest_x(mut self, ddx_px: f32, shift_x: f32) -> Self {
        (self.rest.exact[0], self.rest.exact[2], self.now.exact[0], self.now.exact[2]) = (self.rest.exact[0] + ddx_px, self.rest.exact[2] + ddx_px, self.now.exact[0] + ddx_px, self.now.exact[2] + ddx_px);
        (self.rest.at[0], self.rest.at[2], self.now.at[0], self.now.at[2]) = (self.rest.at[0] + shift_x, self.rest.at[2] + shift_x, self.now.at[0] + shift_x, self.now.at[2] + shift_x);
        self
    }
    /// Updates a steady-target gliding parent's current horizontal edges and remaining glide progress.
    #[inline]
    #[doc(hidden)] pub fn advance_glide_x(mut self, free_x: [f32; 2], at_x: [f32; 2], left: [f32; 4]) -> Self {
        (self.now.exact[0], self.now.exact[2], self.now.at[0], self.now.at[2], self.left) = (free_x[0], free_x[1], at_x[0], at_x[1], left);
        self
    }
    /// True when `other` kept the same resting/vertical state while translating `now` horizontally by `(ddx_px, shift_x)`.
    #[inline]
    #[doc(hidden)] pub fn matches_gliding_x(&self, other: &Self, ddx_px: f32, shift_x: f32) -> bool {
        let eq = |a: f32, b: f32| a.to_bits() == b.to_bits() && !a.is_nan();
        (0..4).all(|k| eq(self.rest.exact[k], other.rest.exact[k]) && eq(self.rest.at[k], other.rest.at[k]))
            && eq(self.now.exact[0] + ddx_px, other.now.exact[0]) && eq(self.now.exact[2] + ddx_px, other.now.exact[2])
            && eq(self.now.exact[1], other.now.exact[1]) && eq(self.now.exact[3], other.now.exact[3])
            && eq(self.now.at[0] + shift_x, other.now.at[0]) && eq(self.now.at[2] + shift_x, other.now.at[2])
            && eq(self.now.at[1], other.now.at[1]) && eq(self.now.at[3], other.now.at[3]) && eq(self.left[1], other.left[1]) && eq(self.left[3], other.left[3])
    }

    /// Its bits, for `paint_keep`'s comparison of inherited snapping geometry.
    #[doc(hidden)] pub fn hash_bits(&self, h: &mut impl std::hash::Hasher) {
        for v in self.rest.exact.iter().chain(&self.rest.at).chain(&self.now.exact).chain(&self.now.at).chain(&self.left) {
            h.write_u32(v.to_bits());
        }
    }
}

/// Rounds half up on the device grid, the same way at every position.
#[doc(hidden)] pub fn round(v: f32) -> f32 {
    (v + 0.5).floor()
}

/// Quantizes a device-pixel offset onto the 1/64 px grid so adding it to a snapped integer
/// coordinate and translating by an integer scroll shift stays bit-exact across `f32` binades.
#[inline(always)]
#[doc(hidden)] pub fn quantize_px(v: f32) -> f32 {
    if v.abs() < 131_072.0 { (v * 64.0).round() / 64.0 + 0.0 } else { v }
}


/// Paint-only whole-pixel snap delta (device px) for a single `El::offset` / `El::live_offset`
/// axis `v` (points) at `scale`: `round(v * scale) - v * scale`, or `0.0` for zero/non-finite.
#[inline]
#[doc(hidden)] pub fn offset_delta_px(v: f32, scale: f32) -> f32 {
    if v == 0.0 || !v.is_finite() || scale <= 0.0 || !scale.is_finite() {
        0.0
    } else {
        round(v * scale) - v * scale
    }
}

/// Applies a paint-only offset snap delta `d_rest` (device px) to exact unquantized edges
/// `exact_edges` (points) before 1/64 px quantization, keeping `(y_base + off) * s + d_rest`
/// free of `snap_rect(y_base + off)`'s ±0.5/64 quantization wobble across fractional offsets.
#[inline]
#[doc(hidden)] pub fn offset_snap_rect(
    exact_edges: [f32; 4],
    d_rest: [f32; 2],
    local_size: [f32; 2],
    scale: f32,
) -> [f32; 4] {
    let mut px = [
        quantize_px(exact_edges[0] * scale + d_rest[0]),
        quantize_px(exact_edges[1] * scale + d_rest[1]),
        quantize_px(exact_edges[2] * scale + d_rest[0]),
        quantize_px(exact_edges[3] * scale + d_rest[1]),
    ];
    for (axis, target) in local_size.into_iter().enumerate() {
        let target_px = quantize_px(target * scale);
        if ((px[axis + 2] - px[axis]) - target_px).abs() < 1.0 / 32.0 {
            px[axis + 2] = px[axis] + target_px;
        }
    }
    px
}

/// `r` (device px edges, `x0, y0, x1, y1`) snapped, and its resting edges. `motion` is how far
/// each edge is from where it comes to rest and `rigid` the translation that snaps as a whole
/// (both device px). On an axis where its rest is centred in `parent`'s, its gaps to the
/// parent's resting rounding match. Each edge's correction toward its resting rounding passes
/// through `ease(edge, correction)`.
#[inline]
#[doc(hidden)] pub fn snap(r: [f32; 4], motion: [f32; 4], rigid: [f32; 2], parent: Option<Rest>, ease: impl FnMut(usize, f32) -> f32) -> ([f32; 4], Rest) {
    snap_with_shift_cap(r, motion, rigid, [round(rigid[0]), round(rigid[1])], parent, false, ease)
}

/// Like [`snap`], with `cap_thin` keeping out-of-flow/pinned thin bars (`0.5 <= extent <= 1.5` px,
/// matching [`line_width`] for 1 pt strokes at 1×–1.5×) at a uniform 1 px extent instead of
/// doubling to 2 px when `rest_a` and `rest_b` straddle a half-pixel. In-flow boxes pass
/// `cap_thin = false` so flush flex/grid siblings share their rounded edge with zero seam.
#[inline]
#[doc(hidden)] pub fn snap_with(r: [f32; 4], motion: [f32; 4], rigid: [f32; 2], parent: Option<Rest>, cap_thin: bool, ease: impl FnMut(usize, f32) -> f32) -> ([f32; 4], Rest) {
    snap_with_shift_cap(r, motion, rigid, [round(rigid[0]), round(rigid[1])], parent, cap_thin, ease)
}

/// Like [`snap`], applying an explicit effective rigid translation `shift` (device px) per axis:
/// `round(rigid[axis])` at rest, or continuous `rigid[axis] + rigid_corr[axis]` during active
/// rigid glide so boxes keep constant integer size and shared edges while gliding sub-pixel.
#[inline]
#[doc(hidden)] pub fn snap_with_shift(r: [f32; 4], motion: [f32; 4], rigid: [f32; 2], shift: [f32; 2], parent: Option<Rest>, ease: impl FnMut(usize, f32) -> f32) -> ([f32; 4], Rest) {
    snap_with_shift_cap(r, motion, rigid, shift, parent, false, ease)
}

/// Core edge snapper combining explicit rigid `shift` with out-of-flow `cap_thin`.
#[inline]
#[doc(hidden)] pub fn snap_with_shift_cap(r: [f32; 4], motion: [f32; 4], rigid: [f32; 2], shift: [f32; 2], parent: Option<Rest>, cap_thin: bool, mut ease: impl FnMut(usize, f32) -> f32) -> ([f32; 4], Rest) {
    let mut out = r;
    let mut rest = Rest { exact: [0.0; 4], at: [0.0; 4] };
    // A scaled layer's edges and its scaled rigid translation each land a little off the 1/64 px
    // grid, so their difference wobbles by up to 1/128 px frame to frame even while the content
    // holds still against the scroll. Back on the grid it holds, and an edge resting on a half
    // pixel rounds the same way every frame instead of flickering a pixel.
    let grid = |v: f32| (v * 64.0).round() / 64.0;
    #[allow(clippy::needless_range_loop, reason = "axis pairs the box's two edges with the same axis's rigid offset")]
    for axis in 0..2 {
        let (a, b) = (axis, axis + 2);
        let (rest_a, rest_b) = (grid(r[a] - motion[a] - rigid[axis]), grid(r[b] - motion[b] - rigid[axis]));
        (rest.exact[a], rest.exact[b]) = (rest_a, rest_b);
        (rest.at[a], rest.at[b]) = (rest_a, rest_b);
        let extent = rest_b - rest_a;
        if extent < 0.5 {
            continue;
        }
        let shift_a = shift[axis];
        let (lo, hi) = parent.and_then(|p| resting(p, axis, (rest_a, rest_b))).unwrap_or_else(|| {
            let lo = round(rest_a);
            let hi = if cap_thin && extent <= 1.5 { lo + 1.0 } else { round(rest_b).max(lo + 1.0) };
            (lo, hi)
        });
        (rest.at[a], rest.at[b]) = (lo, hi);
        for (k, rest, at) in [(a, rest_a, lo), (b, rest_b, hi)] {
            // Built from the rounded edge, so a box at rest lands exactly on whole pixels.
            let (c, eased) = (at - rest, ease(k, at - rest));
            out[k] = if eased == c { at } else { rest + eased } + shift_a + motion[k];
        }
    }
    (out, rest)
}

/// Scales a hairline box (`El::hairline`) by half on its thin axis around its midpoint, matching
/// Chromium's `height: 1px; transform: scaleY(0.5)` (or vertical `scaleX(0.5)`): the 1 pt box
/// snaps its origin `r[axis]` and pre-scale extent `round(extent).max(1.0)` to device pixels,
/// then scales `[0, h]` by 0.5 around `0.5 * extent`:
/// - At 1.0x (`extent = 1.0`, `h = 1.0`): `[lo, lo + 1.0]` at 0.50 alpha (exact 0.50 coverage in
///   row `lo`; `KIND_RECT` evaluates `0.5 - sd`, which gives 0.75 on a 0.5 px thin rect).
/// - At 1.5x (`extent = 1.5`, `h = 2.0`): `[lo + 0.375, lo + 1.375]` (0.625 in `lo`, 0.375 in `lo + 1`).
/// - At 2.0x (`extent = 2.0`, `h = 2.0`): `[lo + 0.5, lo + 1.5]` (1.0 device px centred in 2 px).
#[inline]
#[doc(hidden)] pub fn hairline(mut r: [f32; 4], exact: [f32; 4]) -> ([f32; 4], f32) {
    let (ew, eh) = ((exact[2] - exact[0]).max(0.0), (exact[3] - exact[1]).max(0.0));
    let axis = usize::from(eh <= ew);
    let extent = quantize_px(if axis == 1 { eh } else { ew });
    let h = round(extent).max(1.0);
    let lo = r[axis];
    if 0.5 * h < 1.0 {
        r[axis] = lo;
        r[axis + 2] = lo + 1.0;
        return (r, 0.5 * h);
    }
    let pad = quantize_px(0.25 * extent);
    r[axis] = lo + pad;
    r[axis + 2] = lo + 0.5 * h + pad;
    (r, 1.0)
}

/// A border's or outline's width, or an outline's offset, `w` device px, snapped as Chromium
/// snaps CSS border and outline widths: under a pixel it draws one whole pixel, above that it
/// floors to whole pixels. So 0.5 pt is one crisp pixel at 1×, 1.25× and 1.5×, and 1 pt is one
/// pixel at 1.25× and 1.5×. Zero stays zero; the sign stays.
#[doc(hidden)] pub fn line_width(w: f32) -> f32 {
    if w == 0.0 || !w.is_finite() {
        return w;
    }
    // Scene values sit on a 1/64 px grid, so 2.99 px is 3.
    (w.abs() + 1.0 / 64.0).floor().max(1.0).copysign(w)
}

/// Whether a box paints something its children's gaps show against. Elsewhere centring would
/// cost a pixel of size for nothing.
#[doc(hidden)] pub fn frames(v: &crate::el::Visual) -> bool {
    let border = v.border_width() > 0.0 && (v.border().a > 0.0 || v.border_bottom.is_some() || v.border_linear.is_some()
        || v.group_border.is_some_and(|c| c.a > 0.0) || v.hover_border.is_some_and(|c| c.a > 0.0) || v.press_border.is_some_and(|c| c.a > 0.0));
    v.fill.a > 0.0 || v.hover().a > 0.0 || v.press().a > 0.0
        || v.group_fill.is_some_and(|c| c.a > 0.0) || v.hover_fill.is_some_and(|c| c.a > 0.0) || v.press_fill.is_some_and(|c| c.a > 0.0)
        || v.gradient.is_some() || v.radial.is_some() || border
}

/// The correction a box at rest last frame drew with, now that it starts to glide from `r`:
/// its rounding here, eased toward its centred one over the first pixel it is off centre.
#[doc(hidden)] pub fn start(r: [f32; 4], rigid: [f32; 2], parent: Option<Rest>, cap_thin: bool) -> [f32; 4] {
    let mut now = [0.0; 4];
    snap_with(r, [0.0; 4], rigid, None, cap_thin, |k, c| {
        now[k] = c;
        c
    });
    let Some(p) = parent else { return now };
    #[allow(clippy::needless_range_loop, reason = "axis pairs the box's two edges with the same axis's rigid offset")]
    for axis in 0..2 {
        let (a, b) = (axis, axis + 2);
        let (ra, rb) = (r[a] - rigid[axis], r[b] - rigid[axis]);
        if rb - ra < 0.5 {
            continue;
        }
        if let Some((lo, hi)) = centred(p, (a, b), (ra, rb), 1.0) {
            let w = 1.0 - ((ra - p.exact[a]) - (p.exact[b] - rb)).abs();
            now[a] += (lo - ra - now[a]) * w;
            now[b] += (hi - rb - now[b]) * w;
        }
    }
    now
}

/// Resting edges `lo..hi` on `axis` with equal whole-pixel gaps to `parent`'s resting
/// rounding, if the rest `ra..rb` is centred in the parent's and the parent snaps on that axis.
#[doc(hidden)] pub fn resting(parent: Rest, axis: usize, (ra, rb): (f32, f32)) -> Option<(f32, f32)> {
    let (a, b) = (axis, axis + 2);
    if parent.at[a].fract() != 0.0 || parent.at[b].fract() != 0.0 {
        return None;
    }
    // Scene rects sit on a 1/64 px grid, so a centred box can be off by twice that.
    centred(parent, (a, b), (ra, rb), 1.0 / 16.0)
}

/// Edges `lo..hi` on the axis of edges `a` and `b` with equal whole-pixel gaps to `parent`'s
/// drawn edges, if `ra..rb` is centred in its exact ones to within `slack` px.
fn centred(parent: Rest, (a, b): (usize, usize), (ra, rb): (f32, f32), slack: f32) -> Option<(f32, f32)> {
    let ([pa, pb], [qa, qb]) = ([parent.exact[a], parent.exact[b]], [parent.at[a], parent.at[b]]);
    if ((ra - pa) - (pb - rb)).abs() >= slack {
        return None;
    }
    let gap = round((qb - qa - (rb - ra)) / 2.0);
    (qb - qa - 2.0 * gap >= 1.0).then_some((qa + gap, qb - gap))
}

impl Parent {
    /// Bit-for-bit equality rejecting `NaN` and distinguishing `-0.0` from `+0.0`.
    #[inline]
    #[doc(hidden)] pub fn eq_bits(&self, other: &Self) -> bool {
        let eq4 = |a: &[f32; 4], b: &[f32; 4]| {
            (0..4).all(|k| a[k].to_bits() == b[k].to_bits() && !a[k].is_nan())
        };
        eq4(&self.rest.exact, &other.rest.exact)
            && eq4(&self.rest.at, &other.rest.at)
            && eq4(&self.now.exact, &other.now.exact)
            && eq4(&self.now.at, &other.now.at)
            && eq4(&self.left, &other.left)
    }

    /// True when horizontal resting and current edges `[0, 2]` are bit-identical with no NaNs.
    #[inline]
    #[doc(hidden)] pub fn same_x_bits(&self, other: &Self) -> bool {
        let eq = |a: f32, b: f32| a.to_bits() == b.to_bits() && !a.is_nan();
        eq(self.rest.exact[0], other.rest.exact[0])
            && eq(self.rest.exact[2], other.rest.exact[2])
            && eq(self.rest.at[0], other.rest.at[0])
            && eq(self.rest.at[2], other.rest.at[2])
            && eq(self.now.exact[0], other.now.exact[0])
            && eq(self.now.exact[2], other.now.exact[2])
            && eq(self.now.at[0], other.now.at[0])
            && eq(self.now.at[2], other.now.at[2])
    }

    /// True when vertical resting and current edges `[1, 3]` are bit-identical with no NaNs.
    #[inline]
    #[doc(hidden)] pub fn same_y_bits(&self, other: &Self) -> bool {
        let eq = |a: f32, b: f32| a.to_bits() == b.to_bits() && !a.is_nan();
        eq(self.rest.exact[1], other.rest.exact[1])
            && eq(self.rest.exact[3], other.rest.exact[3])
            && eq(self.rest.at[1], other.rest.at[1])
            && eq(self.rest.at[3], other.rest.at[3])
            && eq(self.now.exact[1], other.now.exact[1])
            && eq(self.now.exact[3], other.now.exact[3])
            && eq(self.now.at[1], other.now.at[1])
            && eq(self.now.at[3], other.now.at[3])
    }

    /// Shifts a non-gliding parent's exact edges by `(ddx_px, ddy_px)` and snapped edges by
    /// `(shift_x, shift_y)`, leaving unchanged axes bit-identical.
    #[inline]
    #[doc(hidden)] pub fn translate_rest_xy(mut self, ddx_px: f32, ddy_px: f32, shift_x: f32, shift_y: f32) -> Self {
        if ddx_px != 0.0 || shift_x != 0.0 {
            self = self.translate_rest_x(ddx_px, shift_x);
        }
        if ddy_px != 0.0 || shift_y != 0.0 {
            (self.rest.exact[1], self.rest.exact[3], self.now.exact[1], self.now.exact[3]) = (
                self.rest.exact[1] + ddy_px,
                self.rest.exact[3] + ddy_px,
                self.now.exact[1] + ddy_px,
                self.now.exact[3] + ddy_px,
            );
            (self.rest.at[1], self.rest.at[3], self.now.at[1], self.now.at[3]) = (
                self.rest.at[1] + shift_y,
                self.rest.at[3] + shift_y,
                self.now.at[1] + shift_y,
                self.now.at[3] + shift_y,
            );
        }
        self
    }
}

impl Rest {
    /// Resting snapped device-pixel edges `[x0, y0, x1, y1]` (less rigid translation).
    #[inline]
    #[doc(hidden)] pub fn at(&self) -> [f32; 4] {
        self.at
    }

    /// Exact-minus-snapped top-left offset `[exact_x - at_x, exact_y - at_y]` with zero steady rigid shift.
    #[inline]
    #[doc(hidden)] pub fn unshifted_exact_off(&self) -> [f32; 2] {
        [self.exact[0] - self.at[0], self.exact[1] - self.at[1]]
    }
}
