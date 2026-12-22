//! An outer shadow under an opaque box, and a border or crisp ring with nothing inside it, cover
//! a quad that shows nothing in its middle. Drawn whole, a window-sized panel's shadow shades
//! every pixel of the panel each frame. Past a size they draw as disjoint bands around that middle
//! instead: `uv` gives each band's window relative to the rect, `[x0, y0, -x1, y1]` (a negative
//! `uv.z` marks it; shader.wgsl `base_vs`), and each band shades exactly what the whole quad did
//! there without overlapping neighbours.
use crate::render::{Instance, Kind, corner_extent};

/// The middle must be at least this many device pixels both ways for bands to pay.
const MIN_HOLE: f32 = 96.0;

/// Pushes the outer shadow `inst` (`KIND_SHADOW` or crisp `KIND_RECT`) of an opaque box at
/// `caster_rel` (`[x - inst.rect[0], y - inst.rect[1], w, h]` in device px) with corner `radii`
/// (negative for continuous corners): the box hides the shadow inside it. Taking the relative
/// offset directly keeps band `uv`s position-invariant across f32 exponent boundaries.
#[doc(hidden)] pub fn push_shadow_rel(out: &mut Vec<Instance>, inst: Instance, caster_rel: [f32; 4], radii: [f32; 4]) {
    // Soft/faded or rounded clips (`inst.fade != [0; 4]`) can reduce the caster's own clip coverage
    // below 1.0 inside the clip rect, letting the shadow bleed through the caster; keep whole.
    if inst.fade != [0; 4]
        || !inst.clip.into_iter().all(f32::is_finite)
        || !inst.rect.into_iter().all(f32::is_finite)
    {
        out.push(inst);
        return;
    }
    let e = radii.map(corner_extent).into_iter().fold(0.0, f32::max) + 1.0;
    let [x, y, w, h] = caster_rel;
    // Restrict the skipped hole to pixels strictly inside `inst.clip` (`clip_alpha == 1.0`): any
    // pixel straddling a fractional clip edge has `clip_alpha < 1.0`, so the clipped caster lets
    // `shadow * clip_alpha * (1 - clip_alpha)` show through.
    let [rx, ry, _, _] = inst.rect;
    let hx0 = (x + e).max(inst.clip[0].ceil() - rx);
    let hy0 = (y + e).max(inst.clip[1].ceil() - ry);
    let hx1 = (x + w - e).min(inst.clip[2].floor() - rx);
    let hy1 = (y + h - e).min(inst.clip[3].floor() - ry);
    let grow = if inst.kind() == Some(Kind::Shadow) {
        inst.params[2] * 3.0 + 1.0
    } else {
        1.0 + inst.params[2] * 2.0
    };
    push(out, inst, [hx0, hy0, hx1, hy1], grow);
}

/// Pushes the outer shadow `inst` of an opaque box at `caster` (device px, x y w h) with
/// corner `radii` (negative for continuous corners): the box hides the shadow inside it.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn push_shadow(out: &mut Vec<Instance>, inst: Instance, caster: [f32; 4], radii: [f32; 4]) {
    push_shadow_rel(out, inst, [caster[0] - inst.rect[0], caster[1] - inst.rect[1], caster[2], caster[3]], radii);
}

/// Pushes the border-only `inst` (its fill clear): nothing draws past its ring.
#[doc(hidden)] pub fn push_ring(out: &mut Vec<Instance>, inst: Instance) {
    let [_, _, w, h] = inst.rect;
    if inst.fill != [0.0; 4]
        || !inst.rect.into_iter().all(f32::is_finite)
        || !inst.radii.into_iter().all(f32::is_finite)
        || !inst.params[0].is_finite()
        || !inst.params[2].is_finite()
        || w <= 0.0
        || h <= 0.0
    {
        out.push(inst);
        return;
    }
    let max_r = (w.min(h) * 0.5).max(0.0);
    let m = inst.params[0].max(0.0) + inst.params[2].max(0.5) + 1.0;
    // Clamp radii to half the shorter side as `sd_rounded` does. Circular corners only need the
    // hole's corner inside the inner arc of radius `r - m` (where `sd_rounded <= -m`), leaving a
    // `sqrt(2)`-tighter inset; continuous corners keep their full `corner_extent` inset.
    let e = inst.radii.into_iter().fold(m, |acc, r| {
        let inset = if r < 0.0 {
            corner_extent(-(-r).min(max_r)) + m
        } else {
            let r = r.min(max_r);
            m + (r - m).max(0.0) * (1.0 - core::f32::consts::FRAC_1_SQRT_2)
        };
        acc.max(inset)
    });
    push(out, inst, [e, e, w - e, h - e], 1.0 + inst.params[2] * 2.0);
}

/// `inst` whole, or as up to four disjoint bands around `hole` (x0 y0 x1 y1 relative to its rect)
/// when the skipped middle is big enough. `grow` is how far the shader grows the quad past the
/// rect. Any side where `hole` already reaches or passes the quad's edge omits that empty band.
#[doc(hidden)] pub fn push(out: &mut Vec<Instance>, inst: Instance, hole: [f32; 4], grow: f32) {
    let [hx0, hy0, hx1, hy1] = hole;
    let [qx0, qy0, qx1, qy1] = [-grow, -grow, inst.rect[2] + grow, inst.rect[3] + grow];
    if inst.uv != [0.0; 4]
        || !(grow.is_finite() && grow >= 0.0)
        || !inst.rect.into_iter().all(f32::is_finite)
        || !hole.into_iter().all(f32::is_finite)
        || ![qx0, qy0, qx1, qy1].into_iter().all(f32::is_finite)
        || !(qx1 > 0.0 && qy1 > qy0 && qx1 > qx0)
    {
        out.push(inst);
        return;
    }
    let mut cx0 = hx0.max(qx0);
    let cy0 = hy0.max(qy0);
    let cx1 = hx1.min(qx1);
    let cy1 = hy1.min(qy1);
    // The left band's right edge carries the band mark as `-cx0 < 0`, so whenever a left band is
    // needed (`cx0 > qx0`) pull the hole's left edge rightwards to `>= 1.0`, shading a thin extra
    // strip strictly inside the safe hole rather than dropping the mark.
    if cx0 > qx0 && cx0 < 1.0 {
        cx0 = 1.0;
    }
    if !(cx1 - cx0 >= MIN_HOLE && cy1 - cy0 >= MIN_HOLE) {
        out.push(inst);
        return;
    }
    for [x0, y0, x1, y1] in [
        [qx0, qy0, qx1, cy0],
        [qx0, cy0, cx0, cy1],
        [cx1, cy0, qx1, cy1],
        [qx0, cy1, qx1, qy1],
    ] {
        if x1 > x0 && y1 > y0 {
            out.push(Instance { uv: [x0, y0, -x1, y1], ..inst });
        }
    }
}
