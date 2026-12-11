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
// its ramp; an inner fade takes over once the active clip sits past the ancestor's ramp, or
// when its opaque end reaches at least as deep inward without brightening the clip boundary.
// When an overflowing inner ramp reaches deeper inward than the outer ramp while the outer
// ramp stays darker at `clip` (such as a sliding sheen crossing a soft-clipped ancestor edge),
// compose both endpoints continuously — preserving the outer boundary progress at `clip` and
// the inner opaque depth inward — so the ramp never jumps as `d_in` crosses zero or `0.5 px`.
// Widths compare by size: a negative one is a linear ramp (`El::clip_fade_linear`), and one
// above `STOP_FADE_BIAS` uses explicit stops (`ScrollFade::stops`).
pub(in crate::runtime) fn inherit_fade(
    width: &mut [f32; 4],
    origin: &mut [f32; 4],
    clip: [f32; 4],
    rect: [f32; 4],
    own: [f32; 4],
) {
    for edge in 0..4 {
        let o = fade_extent(own[edge]);
        if o <= 0.0 {
            continue;
        }
        let w = fade_extent(width[edge]);
        let d_out = if edge < 2 { clip[edge] - origin[edge] } else { origin[edge] - clip[edge] };
        if w == 0.0 || d_out >= w {
            width[edge] = own[edge];
            origin[edge] = rect[edge];
            continue;
        }
        let d_in = if edge < 2 { clip[edge] - rect[edge] } else { rect[edge] - clip[edge] };
        let (d_o, d_i) = (d_out.max(0.0), d_in.max(0.0));
        let (r_out, r_in) = (w - d_o, o - d_i);
        if r_in < r_out {
            continue;
        }
        if d_i * w <= d_o * o {
            width[edge] = own[edge];
            origin[edge] = rect[edge];
        } else if r_in > r_out {
            let eff_w = (r_in * (w / r_out)).min(65504.0);
            let eff_d = (eff_w - r_in).max(0.0);
            width[edge] = with_fade_tag(own[edge], eff_w);
            origin[edge] = if edge < 2 { clip[edge] - eff_d } else { clip[edge] + eff_d };
        }
    }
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