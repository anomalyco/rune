//! Painter-stream instances for what CSS layers between an element's background and its border:
//! the fill drawn on its own under the ring, and inset shadows inside the border
//! (`El::border`, `El::box_shadow`).
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

/// `rect` and its signed `radii` brought in by `by` device pixels on each side, `[top, right,
/// bottom, left]`; each corner's radius shrinks by the wider of its two sides, as the inner
/// edge of a CSS border does.
#[doc(hidden)] pub fn inset_box(rect: [f32; 4], radii: [f32; 4], by: [f32; 4]) -> ([f32; 4], [f32; 4]) {
    let [t, r, b, l] = by;
    let cut = [t.max(l), t.max(r), b.max(r), b.max(l)];
    (
        [rect[0] + l, rect[1] + t, (rect[2] - l - r).max(0.0), (rect[3] - t - b).max(0.0)],
        std::array::from_fn(|k| (radii[k].abs() - cut[k]).max(0.0).copysign(radii[k])),
    )
}

/// Insets a rounded clip mask `(mask_r, own_radii)` (edges `[x0, y0, x1, y1]` and signed corner
/// radii, device px) to the padding box inside `border_inset` (`[top, right, bottom, left]`
/// device px) relative to the element's outer box edges `r`.
///
/// Accounts for `mask_r` clamped inside `r` (such as `El::clip_in_scroll` or trimmed straight
/// edges), preserves continuous-corner radius sign, and returns `(inner_edges, inner_round)`
/// where `inner_round` is `None` when the inset box is empty or all inner radii collapse to zero.
#[doc(hidden)] pub fn inset_round_mask_for_border(
    r: [f32; 4],
    (mask_r, own_radii): ([f32; 4], [f32; 4]),
    border_inset: [f32; 4],
) -> ([f32; 4], Option<([f32; 4], [f32; 4])>) {
    let [it, ir, ib, il] = border_inset;
    let t = (r[1] + it - mask_r[1]).max(0.0);
    let r_side = (mask_r[2] - (r[2] - ir)).max(0.0);
    let b = (mask_r[3] - (r[3] - ib)).max(0.0);
    let l = (r[0] + il - mask_r[0]).max(0.0);
    let (inner_xywh, inner_radii) = inset_box(
        [mask_r[0], mask_r[1], (mask_r[2] - mask_r[0]).max(0.0), (mask_r[3] - mask_r[1]).max(0.0)],
        own_radii,
        [t, r_side, b, l],
    );
    let inner_edges = [
        inner_xywh[0],
        inner_xywh[1],
        inner_xywh[0] + inner_xywh[2],
        inner_xywh[1] + inner_xywh[3],
    ];
    let half = inner_xywh[2].min(inner_xywh[3]) * 0.5;
    let inner_radii = inner_radii.map(|v| {
        if v == 0.0 {
            0.0
        } else {
            let clamped = v.abs().min(half);
            if clamped == 0.0 { 0.0 } else { clamped.copysign(v) }
        }
    });
    let inner_round = (inner_edges[2] > inner_edges[0]
        && inner_edges[3] > inner_edges[1]
        && inner_radii != [0.0; 4])
        .then_some((inner_edges, inner_radii));
    (inner_edges, inner_round)
}

/// Tightens child `(clip, rounded)` to the padding box inside `border_inset` when this element
/// carries `own_round`, returning the inset rounded child clip (if any) for snapshot emission.
#[inline]
#[doc(hidden)] pub fn apply_border_child_clip(
    r: [f32; 4],
    own_round: Option<([f32; 4], [f32; 4])>,
    border_inset: [f32; 4],
    clip: &mut [f32; 4],
    rounded: &mut Option<([f32; 4], [f32; 4])>,
) -> Option<([f32; 4], [f32; 4])> {
    if border_inset == [0.0; 4] {
        return None;
    }
    let own_mask = own_round?;
    let (inner_edges, inner_round) = inset_round_mask_for_border(r, own_mask, border_inset);
    *clip = intersect(*clip, inner_edges);
    if own_mask.1 != [0.0; 4] {
        *rounded = inner_round;
        inner_round
    } else {
        None
    }
}

impl PaintBorderCoreExt for RuntimeCore {
    /// Active snapped device-pixel border inset `[top, right, bottom, left]` for ancestor `p`,
    /// matching `paint_node_box`'s visible-border check. Returns `[0.0; 4]` when unbordered or
    /// transparent.
    fn node_active_border_inset_px(&self, p: usize, s: f32) -> [f32; 4] {
        let n = &self.tree.nodes[p];
        if n.vis.border_width() <= 0.0 {
            return [0.0; 4];
        }
        let inh = &self.paint.inh_scratch[p];
        let o = (inh.opacity * n.vis.paint_alpha).clamp(0.0, 1.0);
        if o <= 0.001 {
            return [0.0; 4];
        }
        let sc = self.paint.inh_mod_of(inh).scale;
        let pcold = self.paint.inh_cold_of(inh);
        let stroke_user_sc = if pcold.screen_units.non_scaling_strokes && sc > 1e-6 { 1.0 } else { sc };
        let bw = pixel_snap::line_width(n.vis.border_width() * s) * stroke_user_sc;
        if bw <= 0.0 {
            return [0.0; 4];
        }
        let focus_flat = n.focus.flat_within && self.focus_within(p);
        let focus_border = n.focus.border.filter(|_| self.focus_ring_visible(p));
        let group_border = n.vis.cold.get().and_then(|c| c.group_border);
        let grp_v = if group_border.is_some() {
            let parent_group = n.parent().map_or(0.0, |pp| self.paint.inh_mod_of(&self.paint.inh_scratch[pp]).group);
            group_paint_lit(&self.scene, self.kbd.focus.keyboard(), self.kbd.focus.path(), n, parent_group)
        } else {
            0.0
        };
        let hov_v = if !focus_flat && (n.vis.tracks_hover_paint() || self.scene.store().is_animating(n.id, P_HOVER_C)) {
            self.scene.get(n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let prs_v = if n.vis.tracks_press() || self.scene.store().is_animating(n.id, P_PRESS_C) {
            self.scene.get(n.id, P_PRESS).unwrap_or(0.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let resolve_border = |rest| {
            paint_tracks::replace_color(
                rest,
                (group_border, grp_v),
                (if focus_flat { None } else { n.vis.hover_border }, hov_v),
                (n.vis.press_border, prs_v),
            )
        };
        let resolved_border = if let Some(fb) = focus_border {
            fb
        } else {
            resolve_border(self.color(n.id, P_BORDER, n.vis.border())).0
        };
        let store = self.scene.store();
        let springing = store.has(n.id, P_BORDER_BOTTOM)
            && (store.is_animating(n.id, P_BORDER_BOTTOM) || store.is_animating(n.id, P_BORDER));
        let bot_a = if focus_border.is_none() && (n.vis.border_bottom.is_some() || springing) {
            let rest_bot = self.color(n.id, P_BORDER_BOTTOM, n.vis.border_bottom.unwrap_or(n.vis.border()));
            resolve_border(rest_bot).0.a
        } else {
            0.0
        };
        let lin_a = if focus_border.is_none() {
            n.vis.border_linear.as_deref().map_or(0.0, |rg| rg.stops.iter().fold(0.0f32, |m, &(_, c)| m.max(c.a)))
        } else {
            0.0
        };
        if resolved_border.a.max(bot_a).max(lin_a) * o <= 0.0005 {
            return [0.0; 4];
        }
        n.vis.border_sides
            .map(|ws| ws.map(|v| pixel_snap::line_width(v * s) * stroke_user_sc))
            .unwrap_or([bw; 4])
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBorderCoreExt {
    fn node_active_border_inset_px(&self, p: usize, s: f32) -> [f32; 4];
}

/// The fill of the bordered box `boxed` (its `ring` instance with the fill set) drawn without
/// its ring, which then draws over what goes between. With `shrink`, an opaque border all round
/// a rounded box pulls it in by half the border's width, as the shader does for a fill and ring
/// drawn together (shader.wgsl `border_over`), and as Chromium's bleed avoidance does.
#[doc(hidden)] pub fn fill_under(boxed: Instance, shrink: bool) -> Instance {
    let [bw, kind, soft, o] = boxed.params;
    let opaque = |c: [f32; 4]| c[3] / o.clamp(1e-6, 1.0) > 0.999;
    let slanted = kind == KIND_RECT && boxed.uv[2] == 0.0 && boxed.uv[3] < 0.0;
    let uniform = kind == KIND_GRADIENT || boxed.uv == [0.0; 4] || slanted;
    let hides = opaque(boxed.border) && (kind != KIND_GRADIENT || opaque(boxed.uv));
    let (rect, radii) = if shrink && uniform && hides && (slanted || boxed.radii != [0.0; 4]) {
        let half_bw = bw * 0.5;
        let gx = if slanted && boxed.rect[3] > 0.0 {
            let t = boxed.uv[0].abs().min(boxed.rect[2] / boxed.rect[3]);
            half_bw * ((1.0 + t * t).sqrt() + t)
        } else {
            half_bw
        };
        inset_box(boxed.rect, boxed.radii, [half_bw, gx, half_bw, gx])
    } else {
        (boxed.rect, boxed.radii)
    };
    let uv = if slanted { boxed.uv } else { [0.0; 4] };
    Instance { rect, radii, border: [0.0; 4], params: [0.0, KIND_RECT, soft, o], uv, ..boxed }
}

/// The inset shadow `sh` in premultiplied `fill`, inside the box `inner` (the padding box, so
/// inside any border). `k_px` is device pixels per local point (element scale times window scale).
#[doc(hidden)] pub fn inset_shadow(sh: &crate::el::Shadow, fill: [f32; 4], inner: ([f32; 4], [f32; 4]), k_px: f32, clip: [f32; 4], fade: [f32; 4]) -> Instance {
    Instance {
        rect: inner.0,
        radii: inner.1,
        fill,
        border: [0.0; 4],
        params: [sh.spread * k_px, KIND_INSET, if sh.blur > 0.0 { (sh.blur * k_px * 0.5).max(0.5) } else { 0.0 }, 1.0],
        uv: [sh.x * k_px, sh.y * k_px, 0.0, 0.0],
        clip,
        fade: crate::render::pack_fade(fade, clip, clip),
    }
}
