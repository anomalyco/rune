//! Soft clip edges: how a fade inherits down the tree, and whether a rect reaches into one.

/// Device-pixel extent of a tagged fade width (`< 0` = linear, `> STOP_FADE_BIAS` = explicit stops).
#[inline]
pub(in crate::runtime) fn fade_extent(w: f32) -> f32 {
    if w > crate::render::STOP_FADE_BIAS {
        w - crate::render::STOP_FADE_BIAS
    } else {
        w.abs()
    }
}

/// Whether `a` and `b` carry the same ramp-curve tag (smoothstep, linear, or explicit stops).
#[inline]
fn same_fade_kind(a: f32, b: f32) -> bool {
    let stops = |v: f32| v > crate::render::STOP_FADE_BIAS;
    stops(a) == stops(b) && (a < 0.0) == (b < 0.0)
}

/// Re-applies `template`'s ramp-kind tag (`< 0` = linear, `> STOP_FADE_BIAS` = explicit stops)
/// to a non-negative device-pixel `extent`.
#[inline]
fn with_fade_tag(template: f32, extent: f32) -> f32 {
    let e = extent.clamp(0.0, 65504.0);
    if template > crate::render::STOP_FADE_BIAS {
        let tagged = crate::render::STOP_FADE_BIAS + e;
        if tagged > crate::render::STOP_FADE_BIAS { tagged } else { e }
    } else if template < 0.0 {
        -e
    } else {
        e
    }
}

// Carry the declaring edge with the inherited width. Descendant clipping must not restart
// its ramp; an inner fade takes over once the active clip sits past the ancestor's ramp.
// While both ramps are active at `clip`, compose them continuously via `(u_eff, r_eff) =
// (min(u_out, u_in), max(r_out, r_in))` — preserving both the darker boundary progress at
// `clip` and the deeper opaque distance inward across all `(w, d_out, o, d_in)` quadrants,
// including narrower inner ramps (`o < w`). Preserve the active outer curve tag until `clip`
// clears the outer ramp (`d_out >= w`) so overlapping mixed linear/smoothstep/stop ramps
// never switch curve shape mid-fade.
// Widths compare by size: a negative one is a linear ramp (`El::clip_fade_linear`), and one
// above `STOP_FADE_BIAS` uses explicit stops (`ScrollFade::stops`).
#[inline]
pub(in crate::runtime) fn inherit_fade(
    width: &mut [f32; 4],
    origin: &mut [f32; 4],
    clip: [f32; 4],
    rect: [f32; 4],
    own: [f32; 4],
) {
    if own == [0.0; 4] {
        return;
    }
    for edge in 0..4 {
        let o = fade_extent(own[edge]);
        if o <= 0.0 || !o.is_finite() {
            continue;
        }
        let w = fade_extent(width[edge]);
        let d_out = if edge < 2 { clip[edge] - origin[edge] } else { origin[edge] - clip[edge] };
        if w <= 0.0 || !w.is_finite() || d_out >= w {
            width[edge] = own[edge];
            origin[edge] = rect[edge];
            continue;
        }
        let d_in = if edge < 2 { clip[edge] - rect[edge] } else { rect[edge] - clip[edge] };
        let (d_o, d_i) = (d_out.max(0.0), d_in.max(0.0));
        if d_i >= o {
            continue;
        }
        let (r_out, r_in) = (w - d_o, o - d_i);
        if r_out <= 0.0 {
            width[edge] = own[edge];
            origin[edge] = rect[edge];
            continue;
        }
        if r_in <= 0.0 || (d_i * w >= d_o * o && r_in <= r_out) {
            continue;
        }
        if d_i * w <= d_o * o && r_in >= r_out {
            width[edge] = if same_fade_kind(width[edge], own[edge]) {
                own[edge]
            } else {
                with_fade_tag(width[edge], o)
            };
            origin[edge] = rect[edge];
        } else {
            // Crossing ramps: keep the darker clip boundary (`min(u_out, u_in)`) and deeper
            // opaque end (`max(r_out, r_in)`) continuously under the outer curve tag.
            let (eff_w, eff_r) = if r_in > r_out {
                ((r_in * (w / r_out)).min(65504.0), r_in)
            } else {
                ((r_out * (o / r_in)).min(65504.0), r_out)
            };
            let eff_d = (eff_w - eff_r).max(0.0);
            width[edge] = with_fade_tag(width[edge], eff_w);
            origin[edge] = if edge < 2 { clip[edge] - eff_d } else { clip[edge] + eff_d };
        }
    }
}

/// Bitmask (`1 << edge` for `edge in 0..4`: left, top, right, bottom) of edges where `own`
/// (anchored at `rect`) and an inherited `width` (anchored at `origin`) have overlapping active
/// soft ramps with different curve tags (smoothstep, linear, or explicit stops) inside `clip`.
///
/// Only the conflicting edges in this mask are isolated onto an enclosing `KIND_LAYER`;
/// non-conflicting edges stay in the inner `(clip, fade, fade_origin)` state so same-curve ramps
/// compose once via [`inherit_fade`] instead of applying twice.
#[inline]
pub(in crate::runtime) fn mixed_fade_overlap_mask(
    width: [f32; 4],
    origin: [f32; 4],
    clip: [f32; 4],
    rect: [f32; 4],
    own: [f32; 4],
) -> u8 {
    if width == [0.0; 4] || own == [0.0; 4] {
        return 0;
    }
    let mut mask = 0u8;
    for edge in 0..4 {
        let o = fade_extent(own[edge]);
        if o <= 0.0 || !o.is_finite() {
            continue;
        }
        let w = fade_extent(width[edge]);
        if w <= 0.0 || !w.is_finite() || same_fade_kind(width[edge], own[edge]) {
            continue;
        }
        let d_out = if edge < 2 { clip[edge] - origin[edge] } else { origin[edge] - clip[edge] };
        if !d_out.is_finite() || d_out >= w {
            continue;
        }
        let d_in = if edge < 2 { clip[edge] - rect[edge] } else { rect[edge] - clip[edge] };
        if d_in < o {
            mask |= 1u8 << edge;
        }
    }
    mask
}

/// Like [`mixed_fade_overlap_mask`], excluding edges where the inherited outer soft fade starts
/// co-located with `clip` (`d_out.abs() <= 0.5` device px).
///
/// Used for scroll viewports whose outer container already fades the same clip edge (for example,
/// a linear fade directly over an explicit-stop `ScrollFade` on the bottom edge). Because the
/// outer edge stays flush at `d_out == 0` instead of sweeping across `d_out == w`, composing that
/// co-located edge directly through [`inherit_fade`] preserves the soft edge fade while keeping
/// the scrollport un-isolated (`depth = 0`) instead of wrapping the entire viewport in an
/// `Rgba16Float` `KIND_LAYER`.
#[inline]
pub(in crate::runtime) fn scroll_mixed_fade_overlap_mask(
    width: [f32; 4],
    origin: [f32; 4],
    clip: [f32; 4],
    rect: [f32; 4],
    own: [f32; 4],
) -> u8 {
    let mut mask = mixed_fade_overlap_mask(width, origin, clip, rect, own);
    if mask == 0 {
        return 0;
    }
    for edge in 0..4 {
        if (mask & (1u8 << edge)) == 0 {
            continue;
        }
        let d_out = if edge < 2 { clip[edge] - origin[edge] } else { origin[edge] - clip[edge] };
        if d_out.abs() <= 0.5 {
            mask &= !(1u8 << edge);
        }
    }
    mask
}

/// Whether `own` (anchored at `rect`) and an inherited `width` (anchored at `origin`) have
/// overlapping active soft ramps with different curve tags (smoothstep, linear, or explicit
/// stops) inside `clip`.
#[inline]
pub(in crate::runtime) fn mixed_fade_overlap(
    width: [f32; 4],
    origin: [f32; 4],
    clip: [f32; 4],
    rect: [f32; 4],
    own: [f32; 4],
) -> bool {
    mixed_fade_overlap_mask(width, origin, clip, rect, own) != 0
}

/// Whether `r` (x0, y0, x1, y1) reaches into a soft edge of `clip`: one fading over `width`
/// from `origin`, edge by edge (left, top, right, bottom).
pub(in crate::runtime) fn in_fade(r: [f32; 4], clip: [f32; 4], width: [f32; 4], origin: [f32; 4]) -> bool {
    let width = width.map(fade_extent);
    (width[0] > 0.0 && r[0] < origin[0] + width[0] && r[2] > clip[0])
        || (width[1] > 0.0 && r[1] < origin[1] + width[1] && r[3] > clip[1])
        || (width[2] > 0.0 && r[2] > origin[2] - width[2] && r[0] < clip[2])
        || (width[3] > 0.0 && r[3] > origin[3] - width[3] && r[1] < clip[3])
}

#[cfg(test)]
#[path = "soft_edges_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "soft_edges_layer_tests.rs"]
mod layer_tests;