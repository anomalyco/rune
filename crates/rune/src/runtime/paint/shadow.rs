//! Painter-stream instances for an element's outer shadows (`El::box_shadow`).
use super::*;
use crate::runtime::tracks as motion_tracks;

/// The box casting the shadows and how they paint, in device pixels.
pub(in crate::runtime) struct Caster {
    pub rect: [f32; 4],
    /// Circular corner radii; shadows keep circular corners.
    pub radii: [f32; 4],
    /// The radii the box itself draws with (negative for continuous corners), for `bands`.
    pub shape: [f32; 4],
    /// Device pixels per local point (element scale times window scale).
    pub k_px: f32,
    pub opacity: f32,
    pub srgb: bool,
    pub clip: [f32; 4],
    pub fade: [f32; 4],
    /// The radius of a hole the shadows leave over the box (negative for continuous corners).
    pub hole: Option<f32>,
    /// The box paints itself solid, hiding the middle of its shadows (bands.rs).
    pub opaque: bool,
}

/// True when no enclosing ancestor rounded clip or tighter own rounded clip can carve away this
/// opaque caster's interior past its own painted rounded box (`box_rect`, `box_radii`).
///
/// A self-clipped rounded panel whose `own_round` shares `box_rect`'s exact edges and whose
/// corners are already covered by `box_radii` (`residual_clip_radii == None`) paints full `1.0`
/// alpha across its entire rounded interior, so its outer shadows keep `cast.opaque = true` and
/// emit thin exterior bands instead of shading the occluded interior.
#[inline]
pub(in crate::runtime::paint) fn own_round_preserves_opaque_caster(
    box_rect: [f32; 4],
    box_radii: [f32; 4],
    pcold_rounded: Option<([f32; 4], [f32; 4])>,
    own_round: Option<([f32; 4], [f32; 4])>,
) -> bool {
    if pcold_rounded.is_some() {
        return false;
    }
    let Some((mask_r, clip_r)) = own_round else {
        return true;
    };
    let box_edges = [
        box_rect[0],
        box_rect[1],
        box_rect[0] + box_rect[2],
        box_rect[1] + box_rect[3],
    ];
    mask_r == box_edges
        && super::content::clip::residual_clip_radii(box_edges, box_radii, mask_r, clip_r).is_none()
}

/// One outer shadow `sh` in colour `c` (straight alpha) under `cast`.
pub(in crate::runtime) fn push_shadow(out: &mut Vec<Instance>, sh: &crate::el::Shadow, c: Color, cast: &Caster) {
    let [x, y, w, h] = cast.rect;
    let sp = pixel_snap::quantize_px(sh.spread * cast.k_px);
    let (dx, dy) = (pixel_snap::quantize_px(sh.x * cast.k_px - sp), pixel_snap::quantize_px(sh.y * cast.k_px - sp));
    let rect = [x + dx, y + dy, w + 2.0 * sp, h + 2.0 * sp];
    if rect[2] <= 0.0 || rect[3] <= 0.0 {
        return;
    }
    let sradii = cast.radii.map(|v| if v > 0.0 { (v + sp).max(0.0) } else { 0.0 });
    let (clip, fade) = (cast.clip, crate::render::pack_fade(cast.fade, cast.clip, cast.clip));
    let fill = premul(c, cast.opacity, cast.srgb);
    let ring = sh.x == 0.0 && sh.y == 0.0;
    // Computing from `(-dx, -dy)` rather than `cast.rect - rect` avoids f32 cancellation against
    // `x`/`y`'s exponent, keeping band and cutout `uv`s position-invariant across scroll and
    // cached-layer hashing.
    let caster_rel = [0.0 - dx, 0.0 - dy, w, h];
    // A crisp offset copy over a hole draws as the sharpest blurred shadow, which can leave one.
    if sh.blur <= 0.0 && (ring || cast.hole.is_none()) {
        // A crisp shadow: a ring when it sits exactly around the box, else a solid
        // offset copy (hidden under an opaque element, as in CSS).
        if ring && sp <= 0.0 {
            return;
        }
        let inst = Instance {
            rect,
            radii: sradii,
            fill: if ring { [0.0; 4] } else { fill },
            border: if ring { fill } else { [0.0; 4] },
            params: [if ring { sp } else { 0.0 }, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip,
            fade,
        };
        if ring {
            bands::push_ring(out, inst);
        } else if cast.opaque {
            bands::push_shadow_rel(out, inst, caster_rel, cast.shape);
        } else {
            out.push(inst);
        }
        return;
    }
    // Over a native material, backdrop blur or dimmed box, the shadow leaves the interior clear:
    // `uv` holds the hole relative to the shadow's rect, `radii[3]` its radius.
    let (radii, uv) = match cast.hole {
        Some(hole) => ([sradii[0], sradii[1], sradii[2], hole], caster_rel),
        None => (sradii, [0.0; 4]),
    };
    let inst = Instance {
        rect,
        radii,
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_SHADOW, (sh.blur * cast.k_px * 0.5).max(0.5), 1.0],
        uv,
        clip,
        fade,
    };
    if cast.opaque {
        bands::push_shadow_rel(out, inst, caster_rel, cast.shape);
    } else {
        out.push(inst);
    }
}

/// Emits outer box-shadows (authored, retreating, and active sticky) for node `n`.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime::paint) fn push_node_outer_shadows(
    out: &mut Vec<Instance>,
    scene: &Scene,
    motion: &motion_tracks::MotionState,
    reduced_motion: bool,
    n: &Node,
    stuck_shadows: (f32, &[crate::el::Shadow]),
    focus_flat: bool,
    cast: &Caster,
) {
    let n_own = n.vis.shadows.len();
    for (k, sh) in n.vis.shadows.iter().chain(stuck_shadows.1).enumerate() {
        let mut c = if k >= n_own {
            sh.color.alpha(sh.color.a * stuck_shadows.0)
        } else if k < P_SHADOWS.len() {
            motion_tracks::scene_color(scene, n.id, P_SHADOWS[k], sh.color)
        } else {
            sh.color
        };
        if k < n_own {
            let la = motion_tracks::shadow_loop_alpha_in(scene, motion, reduced_motion, n.id, k);
            if la != 1.0 { c = c.alpha(c.a * la); }
        }
        if c.a <= 0.0 || sh.inset || (k < n_own && (focus_flat || n.vis.shadow_is_alpha_cast(k))) {
            continue;
        }
        let sh = if k < n_own { motion_tracks::shadow_at_in(scene, motion, reduced_motion, n.id, k, sh) } else { *sh };
        push_shadow(out, &sh, c, cast);
    }
    if !focus_flat {
        for &rs in motion.retreating_shadows_of(n.id) {
            if rs.shadow.inset || rs.alpha_cast { continue; }
            let c = motion_tracks::scene_color(scene, n.id, P_SHADOWS[rs.slot as usize], rs.shadow.color);
            if c.a > 0.0 {
                push_shadow(out, &rs.shadow, c, cast);
            }
        }
    }
}

/// Emits inset box-shadows (authored, retreating, and active sticky) for node `n`.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime::paint) fn push_node_inset_shadows(
    out: &mut Vec<Instance>,
    scene: &Scene,
    motion: &motion_tracks::MotionState,
    reduced_motion: bool,
    n: &Node,
    stuck_shadows: (f32, &[crate::el::Shadow]),
    focus_flat: bool,
    inner: ([f32; 4], [f32; 4]),
    o: f32,
    srgb: bool,
    k_px: f32,
    clip: [f32; 4],
    fade: [f32; 4],
) {
    let n_own = n.vis.shadows.len();
    for (k, sh) in n.vis.shadows.iter().chain(stuck_shadows.1).enumerate() {
        if !sh.inset || (k < n_own && (focus_flat || n.vis.shadow_is_alpha_cast(k))) {
            continue;
        }
        let mut c = if k >= n_own {
            sh.color.alpha(sh.color.a * stuck_shadows.0)
        } else if k < P_SHADOWS.len() {
            motion_tracks::scene_color(scene, n.id, P_SHADOWS[k], sh.color)
        } else {
            sh.color
        };
        if k < n_own {
            let la = motion_tracks::shadow_loop_alpha_in(scene, motion, reduced_motion, n.id, k);
            if la != 1.0 { c = c.alpha(c.a * la); }
        }
        if c.a <= 0.0 {
            continue;
        }
        let sh = if k < n_own { motion_tracks::shadow_at_in(scene, motion, reduced_motion, n.id, k, sh) } else { *sh };
        out.push(border_paint::inset_shadow(&sh, premul(c, o, srgb), inner, k_px, clip, fade));
    }
    if !focus_flat {
        for &rs in motion.retreating_shadows_of(n.id) {
            if !rs.shadow.inset || rs.alpha_cast { continue; }
            let c = motion_tracks::scene_color(scene, n.id, P_SHADOWS[rs.slot as usize], rs.shadow.color);
            if c.a > 0.0 {
                out.push(border_paint::inset_shadow(&rs.shadow, premul(c, o, srgb), inner, k_px, clip, fade));
            }
        }
    }
}

#[cfg(test)]
#[path = "shadow_tests.rs"]
mod tests;
