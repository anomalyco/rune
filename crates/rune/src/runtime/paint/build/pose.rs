//! Per-node pose helpers extracted from `build`: sticky and flight inheritance, static-scale
//! settling, sticky frame bounds, matched-flight cover, and loop wake scheduling.
use super::*;

#[inline(always)]
pub(super) fn step_static_scale(
    static_scales: &mut HashMap<NodeId, ScaleSettle>,
    scale_frame: &mut Option<AnotherFrame>,
    node_id: NodeId,
    tracked_scale: f32,
    t: f64,
    settled: bool,
    has_live_scale: bool,
) -> bool {
    let seen = static_scales.entry(node_id).or_insert(ScaleSettle::Still(tracked_scale));
    let moving = matches!(seen.step(tracked_scale, t, settled, 1e-5, true), crate::machine::Effects::One(_));
    if !has_live_scale && moving {
        *scale_frame = Some(AnotherFrame);
    }
    moving
}

#[inline(always)]
pub(super) fn update_sticky_frame(sticky_frame: &mut [[f32; 8]], i: usize, n: &Node, raw_edges: [f32; 4]) {
    let up = n.parent().map_or(sticky::UNBOUNDED, |pr| sticky_frame[pr]);
    // Content scrolls without end on a viewport's scrolling axes; non-scrolling axes
    // bound sticky children to this node's content box.
    let sc_y = n.scroll.is_some() && n.scroll_axes.y();
    let sc_x = n.scroll.is_some() && n.scroll_axes.x();
    let v = if sc_y {
        [raw_edges[1], raw_edges[3], f32::NEG_INFINITY, f32::INFINITY]
    } else {
        [up[0], up[1], raw_edges[1] + n.inset[1], raw_edges[3] - n.inset[3]]
    };
    let x = if sc_x {
        [raw_edges[0], raw_edges[2], f32::NEG_INFINITY, f32::INFINITY]
    } else {
        [up[4], up[5], raw_edges[0] + n.inset[0], raw_edges[2] - n.inset[2]]
    };
    sticky_frame[i] = [v[0], v[1], v[2], v[3], x[0], x[1], x[2], x[3]];
}

/// Presented `[w_frac, h_frac]` from `El::live_w_frac` / `El::live_h_frac`, clamped `>= 0.0`.
/// Returns `[None, None]` in O(1) without touching the animation store when `n` has no live
/// bindings.
#[inline(always)]
pub(in crate::runtime) fn size_frac(scene: &Scene, n: &Node) -> [Option<f32>; 2] {
    let Some(cold) = n.cold.get() else { return [None, None] };
    if cold.live.is_empty() {
        return [None, None];
    }
    let mut out = [None, None];
    for b in &cold.live {
        match b.property {
            crate::live::Property::WidthFrac => {
                out[0] = Some(scene.get(n.id, P_W_FRAC).unwrap_or(1.0).max(0.0));
            }
            crate::live::Property::HeightFrac => {
                out[1] = Some(scene.get(n.id, P_H_FRAC).unwrap_or(1.0).max(0.0));
            }
            _ => {}
        }
    }
    out
}

/// Target `[w_frac, h_frac]` at rest for `pixel_snap` gliding while a smoothed `live_w_frac` /
/// `live_h_frac` spring is in flight.
#[inline(always)]
pub(super) fn rest_size_frac(scene: &Scene, n: &Node, cur: [Option<f32>; 2]) -> [Option<f32>; 2] {
    let store = scene.store();
    [
        cur[0].map(|v| store.target(n.id, P_W_FRAC).unwrap_or(v).max(0.0)),
        cur[1].map(|v| store.target(n.id, P_H_FRAC).unwrap_or(v).max(0.0)),
    ]
}

/// Scales `[x0, y0, x1, y1]` along X and/or Y by `frac` (`>= 0.0`) anchored at `origin`
/// (default `[0.5, 0.5]`), leaving unbound axes bit-identical.
#[inline(always)]
pub(in crate::runtime) fn apply_size_frac(mut edges: [f32; 4], origin: Option<[f32; 2]>, frac: [Option<f32>; 2]) -> [f32; 4] {
    if frac[0].is_none() && frac[1].is_none() {
        return edges;
    }
    let [ox, oy] = origin.unwrap_or([0.5, 0.5]);
    if let Some(wf) = frac[0] {
        let wf = if wf.is_finite() { wf.max(0.0) } else { 0.0 };
        if wf != 1.0 {
            let w = (edges[2] - edges[0]).max(0.0);
            let nw = (w * wf).min(1e15);
            if ox == 0.0 {
                edges[2] = edges[0] + nw;
            } else if ox == 1.0 {
                edges[0] = edges[2] - nw;
            } else {
                let x0 = edges[0] + ox * (w - nw);
                edges[0] = x0;
                edges[2] = x0 + nw;
            }
        }
    }
    if let Some(hf) = frac[1] {
        let hf = if hf.is_finite() { hf.max(0.0) } else { 0.0 };
        if hf != 1.0 {
            let h = (edges[3] - edges[1]).max(0.0);
            let nh = (h * hf).min(1e15);
            if oy == 0.0 {
                edges[3] = edges[1] + nh;
            } else if oy == 1.0 {
                edges[1] = edges[3] - nh;
            } else {
                let y0 = edges[1] + oy * (h - nh);
                edges[1] = y0;
                edges[3] = y0 + nh;
            }
        }
    }
    edges
}

/// Resting edges for an actively animating `live_w_frac` / `live_h_frac` spring, or `None` when
/// neither fraction is springing or the resting edges already match `cur_edges`.
#[inline(always)]
pub(super) fn frac_rest_edges(
    scene: &Scene,
    n: &Node,
    base_edges: [f32; 4],
    cur_edges: [f32; 4],
    cur: [Option<f32>; 2],
) -> Option<[f32; 4]> {
    if cur[0].is_none() && cur[1].is_none() {
        return None;
    }
    let store = scene.store();
    if !(cur[0].is_some() && store.is_animating(n.id, P_W_FRAC))
        && !(cur[1].is_some() && store.is_animating(n.id, P_H_FRAC))
    {
        return None;
    }
    let rest_edges = apply_size_frac(base_edges, n.vis.origin, rest_size_frac(scene, n, cur));
    (rest_edges != cur_edges).then_some(rest_edges)
}

/// Destination transform a lifted matched flight blends into as `prop::TRAVEL` runs from 0 to 1.
#[derive(Clone, Copy)]
pub(super) struct FlightDest {
    held: (f32, [f32; 2], [f32; 2]),
    dxy: [f32; 2],
    anc_off: [f32; 2],
    travel: [f32; 2],
    root_dy: f32,
}

/// Sum of `prop::OFFSET` (`live_offset` and `El::offset`) across a node's ancestors in `scene`.
#[inline]
pub(in crate::runtime) fn ancestor_scene_offset(nodes: &[Node], scene: &Scene, parent: Option<usize>) -> [f32; 2] {
    let mut off = [0.0f32; 2];
    let mut cur = parent;
    while let Some(pi) = cur {
        if let Some(o) = scene.get(nodes[pi].id, prop::OFFSET) {
            off[0] += o.x;
            off[1] += o.y;
        }
        cur = nodes[pi].parent();
    }
    off
}

/// Edge delta `rest - end` between where a matched flight lands on screen (under `held` zoom,
/// ancestor scene offsets `anc_off` and scroll/growth `dxy`) and where its scene path ends.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn flight_rest_delta(
    scene: &Scene,
    n: &Node,
    p_rect: rune_motion::Rect,
    own_sc: f32,
    row_h: f32,
    held: (f32, [f32; 2], [f32; 2]),
    dxy: [f32; 2],
    anc_off: [f32; 2],
    root_dy: f32,
) -> [f32; 4] {
    let (k_d, a_d, a_to) = held;
    let frac = size_frac(scene, n);
    if (k_d - 1.0).abs() <= 1e-5
        && a_d == a_to
        && dxy == [0.0, root_dy]
        && anc_off == [0.0; 2]
        && (own_sc - 1.0).abs() <= 1e-5
        && frac == [None, None]
    {
        return [0.0; 4];
    }
    let own_off = scene.get(n.id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
    let (end_rect, anc_off) = match scene.path_end(n.id) {
        Some(r) => (r.translated(own_off), anc_off),
        // Path ended while exiting: `p_rect` already rides `parent_origin` (includes `anc_off`).
        None => (p_rect, [0.0; 2]),
    };
    let mut end = end_rect.edges();
    if row_h >= 0.0 {
        end[3] = end[1] + row_h;
    }
    let rest_raw = apply_size_frac([
        end[0] + anc_off[0] + dxy[0],
        end[1] + anc_off[1] + dxy[1],
        end[2] + anc_off[0] + dxy[0],
        end[3] + anc_off[1] + dxy[1],
    ], n.vis.origin, frac);
    let rest = if (own_sc - 1.0).abs() > 1e-5 {
        let pivot = match n.vis.origin {
            Some([ox, oy]) => [end_rect.x + anc_off[0] + ox * end_rect.w, end_rect.y + anc_off[1] + oy * end_rect.h],
            None => [end_rect.x + anc_off[0] + 0.5 * end_rect.w, end_rect.y + anc_off[1] + 0.5 * end_rect.h],
        };
        let centre = [pivot[0] + dxy[0], pivot[1] + dxy[1]];
        let centre_to = [a_to[0] + (centre[0] - a_d[0]) * k_d, a_to[1] + (centre[1] - a_d[1]) * k_d];
        let full = k_d * own_sc;
        [
            centre_to[0] + (rest_raw[0] - centre[0]) * full,
            centre_to[1] + (rest_raw[1] - centre[1]) * full,
            centre_to[0] + (rest_raw[2] - centre[0]) * full,
            centre_to[1] + (rest_raw[3] - centre[1]) * full,
        ]
    } else if (k_d - 1.0).abs() > 1e-5 || a_d != a_to {
        [
            a_to[0] + (rest_raw[0] - a_d[0]) * k_d,
            a_to[1] + (rest_raw[1] - a_d[1]) * k_d,
            a_to[0] + (rest_raw[2] - a_d[0]) * k_d,
            a_to[1] + (rest_raw[3] - a_d[1]) * k_d,
        ]
    } else {
        rest_raw
    };
    [rest[0] - end[0], rest[1] - (end[1] + root_dy), rest[2] - end[2], rest[3] - (end[3] + root_dy)]
}

/// Screen-space edges of a lifted matched flight, blending straight from its take-off rect at
/// `travel = 0` to its resting rect under `dest` at `travel = 1`.
#[inline(always)]
pub(super) fn flight_frame(
    scene: &Scene,
    n: &Node,
    p: &rune_motion::Presented,
    own_sc: f32,
    row_h: f32,
    dest: FlightDest,
) -> [f32; 4] {
    let mut cur = p.rect.edges();
    if row_h >= 0.0 {
        cur[3] = cur[1] + row_h;
    }
    cur[1] += dest.root_dy;
    cur[3] += dest.root_dy;
    let delta = flight_rest_delta(scene, n, p.rect, own_sc, row_h, dest.held, dest.dxy, dest.anc_off, dest.root_dy);
    if delta == [0.0; 4] {
        return cur;
    }
    [
        cur[0] + delta[0] * dest.travel[0],
        cur[1] + delta[1] * dest.travel[1],
        cur[2] + delta[2] * dest.travel[0],
        cur[3] + delta[3] * dest.travel[1],
    ]
}

/// Device-pixel pivot for `El::rotate`: during a matched flight, pivot about the flying
/// rect's own origin so the turned layer tracks `rect_pt` continuously from source to target.
#[inline(always)]
pub(super) fn turn_pivot(flight_dest: Option<FlightDest>, origin: Option<[f32; 2]>, rect_pt: [f32; 4], centre_to: [f32; 2], s: f32) -> [f32; 2] {
    if flight_dest.is_some() {
        let [ox, oy] = origin.unwrap_or([0.5, 0.5]);
        [(rect_pt[0] + ox * (rect_pt[2] - rect_pt[0])) * s, (rect_pt[1] + oy * (rect_pt[3] - rect_pt[1])) * s]
    } else {
        [centre_to[0] * s, centre_to[1] * s]
    }
}

#[inline(always)]
pub(super) fn flight_cover(
    launches: &flights::Launches,
    node_id: NodeId,
    n: &Node,
    rect_pt: [f32; 4],
    sc: f32,
) -> Option<(f32, [f32; 2])> {
    if launches.launched(node_id) {
        return None;
    }
    let (pw, ph) = (rect_pt[2] - rect_pt[0], rect_pt[3] - rect_pt[1]);
    if n.vis.cold.get().is_some_and(|c| c.flight_crop) {
        // `El::matched_crop`: at its own size, from the leading edge.
        let k = sc.max(1e-3);
        Some((k, [0.0, (ph - n.local.h * k) * 0.5]))
    } else {
        let k = (pw / n.local.w).max(ph / n.local.h).max(1e-3);
        Some((k, [(pw - n.local.w * k) * 0.5, (ph - n.local.h * k) * 0.5]))
    }
}

impl RuntimeCore {
    #[inline(always)]
    fn exempt_sticky_fade(
        &self,
        i: usize,
        viewport: Option<usize>,
        slot: usize,
        pinh: &Inh,
        pcold_buf: &mut Option<InhCold>,
    ) {
        let Some(viewport) = viewport.filter(|&v| self.tree.nodes[v].scroll_edges.fade > 0.0) else { return };
        let Some(parent) = self.tree.nodes[i].parent() else { return };
        let (w0, o0) = self.sticky_fade(parent, viewport, slot, false);
        let (w1, o1) = self.sticky_fade(parent, viewport, slot, true);
        let pcold = pcold_buf.get_or_insert_with(|| *self.paint.inh_cold_of(pinh));
        pcold.fade[slot] = w0;
        pcold.fade_origin[slot] = o0;
        pcold.paint_fade[slot] = w1;
        pcold.paint_fade_origin[slot] = o1;
    }

    #[inline(always)]
    pub(super) fn apply_sticky_inh(
        &mut self,
        i: usize,
        node_parent: Option<usize>,
        p: &rune_motion::Presented,
        pinh: &mut Inh,
        pcold_buf: &mut Option<InhCold>,
        layers: &[(usize, usize, usize)],
    ) -> f32 {
        // `El::stuck_fade`: how much of a stuck header's title shows.
        let mut kids_fade = 1.0f32;
        let sticky_y = self.sticky_y_of(i);
        let sticky_x = self.sticky_x_of(i);
        if sticky_y.is_none() && sticky_x.is_none() {
            return kids_fade;
        }
        let own_off = self.scene.get(self.tree.nodes[i].id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
        let (top, left) = (p.rect.y - own_off.y + pinh.dy, p.rect.x - own_off.x + pinh.dx);
        let h = if self.paint.row_h[i] >= 0.0 { self.paint.row_h[i] } else { p.rect.h };
        let rect = [top, top + h, left, left + p.rect.w];
        let mut stuck_xy = [0.0f32; 2];

        if let Some(&(_, band_top)) = self.scroll.sticky_bands.iter().find(|b| Some(b.0) == node_parent) {
            pinh.paint_clip[1] = band_top;
        }
        if let Some((edge, inset, tail)) = sticky_y {
            let (frame, viewport) = self.sticky_frame_of(i, edge);
            let dy = sticky::shift(edge, if tail { inset - h } else { inset }, rect, frame);
            stuck_xy[1] = dy;
            if edge == crate::el::StickyEdge::Top {
                kids_fade = self.stuck_fade(i, top + dy, pinh.dy);
            }
            pinh.dy += dy;
            pinh.scroll_rigid(1, dy);
            // A header stuck vertically cancels the viewport scroll offset and pins to the
            // viewport edge; drop any inherited content-reflow phase so it stays flush with it.
            let clear_snap = dy != 0.0 && {
                let c = pcold_buf.as_ref().unwrap_or_else(|| self.paint.inh_cold_of(pinh));
                c.in_scroll || c.snap_phase != 0.0 || c.snap_phase_err != 0.0 || c.snap_phase_exact != 0.0
            };
            if clear_snap {
                let pc = pcold_buf.get_or_insert_with(|| *self.paint.inh_cold_of(pinh));
                pc.clear_scroll_snap();
            }
            let slot = if edge == crate::el::StickyEdge::Top { 1 } else { 3 };
            self.exempt_sticky_fade(i, viewport, slot, pinh, pcold_buf);
            if !layers.is_empty() { self.note_nested_sticky_sfb_exempt(i, viewport, slot, layers); }
        }
        if let Some((edge, inset)) = sticky_x {
            let (frame, viewport) = self.sticky_frame_of(i, edge);
            let dx = sticky::shift(edge, inset, rect, frame);
            stuck_xy[0] = dx;
            pinh.dx += dx;
            pinh.scroll_rigid(0, dx);
            let slot = if edge == crate::el::StickyEdge::Left { 0 } else { 2 };
            self.exempt_sticky_fade(i, viewport, slot, pinh, pcold_buf);
            if !layers.is_empty() { self.note_nested_sticky_sfb_exempt(i, viewport, slot, layers); }
        }
        self.scroll.stuck[i] = stuck_xy;
        kids_fade
    }
}

impl crate::runtime::tracks::MotionState {
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn settle_lifted(
        &self,
        node_id: NodeId,
        node_parent: Option<usize>,
        paint: &paint_state::PaintState,
        pinh: &mut Inh,
        pcold: &mut InhCold,
        scale: f32,
        dxy: [f32; 2],
        anchor: [f32; 2],
        anchor_to: [f32; 2],
    ) {
        let [clip, fade, fade_origin]: [[f32; 4]; 3] = if self.launches().flying(node_id) {
            [crate::render::NO_CLIP, [0.0; 4], pcold.fade_origin]
        } else {
            pcold.outer.unwrap_or_else(|| {
                let clip = if pinh.turn != 0 { screen_clip_of(node_parent, &paint.inh_scratch, &paint.turn_scratch) } else { pinh.clip };
                [clip, pcold.fade, pcold.fade_origin]
            })
        };
        pinh.opacity = 1.0;
        pinh.paint_opacity = 1.0;
        pinh.hit_opacity = 1.0;
        pinh.clip = clip;
        pinh.paint_clip = clip;
        pinh.scale = scale;
        pinh.dx = dxy[0];
        pinh.dy = dxy[1];
        pinh.scale_motion = ScaleMotion::Still;
        pinh.set_scale_tracked(false);
        pinh.set_in_cache(false);
        pinh.set_skip_paint(false);
        pinh.turn = 0;
        pcold.fade = fade;
        pcold.fade_origin = fade_origin;
        pcold.paint_fade = fade;
        pcold.paint_fade_origin = fade_origin;
        pcold.rounded = None;
        pcold.group_hidden = false;
        pcold.anchor = anchor;
        pcold.anchor_to = anchor_to;
        pcold.blur = 0.0;
        pcold.brightness = 1.0;
        pcold.color_matrix = None;
        pcold.cover = [0.0; 2];
        pcold.outer = None;
        pcold.scale_target = scale;
        pcold.scale_lands_at_one = (scale - 1.0).abs() <= 1e-5;
        pcold.press_off_by = [0.0; 2];
        pcold.snap_layer = 0;
        pcold.snap_parent = None;
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn flight_inh(
        &mut self,
        nodes: &[Node],
        paint: &paint_state::PaintState,
        scene: &Scene,
        commit_gen: u64,
        node_id: NodeId,
        node_parent: Option<usize>,
        lifted: bool,
        presented_y: f32,
        target_y: f32,
        root_dy: f32,
        env_scale: f32,
        clip_scale: f32,
        viewport: (f32, f32),
        live: bool,
        pinh: &mut Inh,
        pcold: &mut InhCold,
    ) -> Option<FlightDest> {
        let dxy = [pinh.dx - pcold.cover[0], pinh.dy - pcold.cover[1]];
        if lifted && self.launches().launched(node_id) {
            let orig_clip_top = if pinh.turn != 0 {
                screen_clip_of(node_parent, &paint.inh_scratch, &paint.turn_scratch)[1]
            } else {
                pinh.clip[1]
            };
            // An ancestor paint layer folds `paint_clip` / `paint_fade` into `clip` / `fade` and
            // resets them, so keep hit-test and paint top fades distinct while falling back cleanly.
            let dest_paint_top = pinh.paint_clip[1].max(orig_clip_top);
            let orig_hit_top_fade = (pcold.fade[1], pcold.fade_origin[1]);
            let orig_paint_top_fade = if pcold.paint_fade[1] != 0.0
                && (pinh.paint_clip[1] >= orig_clip_top
                    || pcold.paint_fade_origin[1] + super::super::soft_edges::fade_extent(pcold.paint_fade[1]) > dest_paint_top)
            {
                (pcold.paint_fade[1], pcold.paint_fade_origin[1])
            } else {
                orig_hit_top_fade
            };
            let (scale, anchor, anchor_to) = pcold.still;
            self.settle_lifted(node_id, node_parent, paint, pinh, pcold, scale, dxy, anchor, anchor_to);
            let raw_dy = pinh.dy;
            let fix = self.launches_mut().offset_fix(scene, node_id, [pinh.dx, pinh.dy], commit_gen, live);
            (pinh.dx, pinh.dy) = (pinh.dx + fix[0], pinh.dy + fix[1]);
            let cur_top_pt = anchor_to[1] + (presented_y + pinh.dy - anchor[1]) * scale;
            let dest_top_pt = anchor_to[1] + (target_y + raw_dy - anchor[1]) * scale;
            let mut clip = self.launches().slot_clip(scene, node_id, cur_top_pt, dest_top_pt, env_scale)
                .unwrap_or(crate::render::NO_CLIP);
            let mut paint_clip = clip;
            let slot_top = clip[1];
            let upward = self.launches().source_top(node_id).is_some_and(|st| st * env_scale >= dest_paint_top - 1.0);
            // When launching upward from below the destination's top clip (e.g. a prompt rising
            // from the composer into a timeline under a sticky session header), preserve the
            // destination's top clip and sticky-header paint clip so tall bubbles never paint
            // over header chrome while airborne.
            if upward {
                clip[1] = clip[1].max(orig_clip_top);
                paint_clip[1] = paint_clip[1].max(dest_paint_top);
            }
            // Soften the active top clip edge without popping on handoff or landing: keep the
            // destination's sticky-header fade whenever it reaches at least as deep as the unroll
            // feather, and otherwise slide the 16 pt linear unroll feather from `slot_top` so
            // `pack_fade` glides smoothly under even a hard top clip.
            let feather_max = (16.0 * scale * env_scale).clamp(0.0, 65504.0);
            let hidden_px = self.launches().slot_hidden_top_px(scene, node_id, env_scale);
            let unroll_active = hidden_px > 0.5 && slot_top > crate::render::NO_CLIP[1] + 1.0;
            let unroll_feather = feather_max.min(hidden_px);
            if upward {
                if orig_hit_top_fade.0 != 0.0 {
                    pcold.fade[1] = orig_hit_top_fade.0;
                    pcold.fade_origin[1] = orig_hit_top_fade.1;
                }
                let orig_end = if orig_paint_top_fade.0 != 0.0 {
                    orig_paint_top_fade.1 + super::super::soft_edges::fade_extent(orig_paint_top_fade.0)
                } else {
                    f32::NEG_INFINITY
                };
                if unroll_active && slot_top + unroll_feather > paint_clip[1] && slot_top + unroll_feather > orig_end {
                    pcold.paint_fade[1] = -unroll_feather;
                    pcold.paint_fade_origin[1] = slot_top;
                } else if orig_paint_top_fade.0 != 0.0 {
                    pcold.paint_fade[1] = orig_paint_top_fade.0;
                    pcold.paint_fade_origin[1] = orig_paint_top_fade.1;
                }
            } else if unroll_active {
                pcold.paint_fade[1] = -unroll_feather;
                pcold.paint_fade_origin[1] = slot_top;
                pcold.fade[1] = -unroll_feather;
                pcold.fade_origin[1] = slot_top;
            }
            // Soften the launching slot's bottom clip while the rising element still extends past
            // it, tapering to 0 as its bottom clears the slot.
            if clip[3] < crate::render::NO_CLIP[3] - 1.0
                && let Some(p) = scene.presented(node_id)
            {
                let cur_bot_px = (cur_top_pt + p.rect.h * scale) * env_scale;
                let below_px = (cur_bot_px - clip[3]).max(0.0);
                if below_px > 0.5 {
                    let feather = feather_max.min(below_px);
                    pcold.paint_fade[3] = -feather;
                    pcold.paint_fade_origin[3] = clip[3];
                    pcold.fade[3] = -feather;
                    pcold.fade_origin[3] = clip[3];
                }
            }
            pinh.clip = clip;
            pinh.paint_clip = paint_clip;
            return None;
        }
        let held = pcold.held;
        let travel = scene.get(node_id, prop::TRAVEL).map_or([1.0, 1.0], |v| [v.x, v.y]);
        let k_t = (0.5 * (travel[0] + travel[1])).clamp(0.0, 1.0);
        let scale = 1.0 + (held.0 - 1.0) * k_t;
        let anc_off = ancestor_scene_offset(nodes, scene, node_parent);
        if lifted {
            self.settle_lifted(node_id, node_parent, paint, pinh, pcold, scale, dxy, [0.0; 2], [0.0; 2]);
            self.flight_clips_mut().apply(node_id, travel, clip_scale, viewport, live, pinh, pcold);
        } else {
            pinh.scale = scale;
            pinh.dx = dxy[0];
            pinh.dy = dxy[1];
            pinh.scale_motion = ScaleMotion::Still;
            pinh.set_scale_tracked(false);
            pcold.anchor = [0.0; 2];
            pcold.anchor_to = [0.0; 2];
            pcold.cover = [0.0; 2];
            pcold.outer = None;
            pcold.scale_target = scale;
            pcold.press_off_by = [0.0; 2];
            pcold.snap_layer = 0;
            pcold.snap_parent = None;
        }
        Some(FlightDest { held, dxy, anc_off, travel, root_dy })
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn schedule_loop_wake(
        &mut self,
        paint: &mut paint_state::PaintState,
        scene: &Scene,
        clock: f64,
        time_scale: f32,
        node_id: NodeId,
        lnow: f64,
        now: f64,
        ambient: &mut Option<f32>,
    ) {
        if let Some(track) = self.loop_track(node_id).copied() {
            let node_k = scene.store().node_time_scale(node_id) as f64;
            let wall_clock = matches!(track.spec().kind, rune_motion::LoopKind::OpacityCycle(_));
            let active = track.active(lnow);
            let running = time_scale > 0.0 && node_k > 0.0;
            let armed_dwell = if active && running && let Some(rem) = track.dwell_remaining(lnow) {
                let window_rem = rem / node_k;
                let window_wake = now + window_rem;
                let wall_rem = window_rem / f64::from(time_scale);
                let wake = clock + wall_rem;
                if wall_rem.is_finite() && wall_rem > 0.0 && window_wake.is_finite() && wake.is_finite() && wake > clock && window_wake > now {
                    paint.note_cycle_other_deadline();
                    self.arm_loop_wake(wake, window_wake);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if armed_dwell {
                // Single timer wake at the end of the flat `Easing::Piecewise` dwell segment.
            } else if let Some(dt) = track.frame_interval().filter(|_| active) {
                if wall_clock || running {
                    *ambient = Some(ambient.map_or(dt as f32, |a| a.min(dt as f32)));
                    let wake = clock + dt;
                    self.arm_loop_wake(wake, now + dt * time_scale as f64);
                }
            } else if running {
                self.mark_loops_active(active);
            }
            if running && let Some(start) = track.pending_start(lnow) {
                let window_start = now + (start - lnow) / node_k;
                paint.note_cycle_other_deadline();
                let wake = clock + (window_start - now) / time_scale as f64;
                self.arm_loop_wake(wake, window_start);
            }
        }
    }
}

/// Product of node `n`'s active element-state scales (`El::press_scale`, `El::hover_scale`, and
/// `El::group_scale`). Returns `1.0` with zero store lookups when none are set.
#[inline]
pub(in crate::runtime) fn interaction_scale(scene: &Scene, n: &Node) -> f32 {
    let has_press = n.handlers.get().is_some_and(|h| h.press_scale.is_some());
    let (has_hover, has_group) = n.vis.cold.get().map_or((false, false), |c| {
        (c.hover_scale.is_some(), c.group_scale.is_some())
    });
    if !has_press && !has_hover && !has_group {
        return 1.0;
    }
    let pk = if has_press { scene.get(n.id, P_PRESS_SCALE).unwrap_or(1.0) } else { 1.0 };
    let hk = if has_hover { scene.get(n.id, P_HOVER_SCALE).unwrap_or(1.0) } else { 1.0 };
    let gk = if has_group { scene.get(n.id, P_GROUP_SCALE).unwrap_or(1.0) } else { 1.0 };
    pk * hk * gk
}

/// Returns `(current, target, animating)` for node `n`'s composed element-state scales
/// (`press_scale` × `hover_scale` × `group_scale`), skipping all store lookups when none are set.
#[inline]
pub(super) fn interaction_scales(scene: &Scene, n: &Node) -> (f32, f32, bool) {
    let has_press = n.handlers.get().is_some_and(|h| h.press_scale.is_some());
    let (has_hover, has_group) = n.vis.cold.get().map_or((false, false), |c| {
        (c.hover_scale.is_some(), c.group_scale.is_some())
    });
    if !has_press && !has_hover && !has_group {
        return (1.0, 1.0, false);
    }
    let store = scene.store();
    let sample = |on: bool, prop: rune_motion::Prop<f32>| -> (f32, f32, bool) {
        if !on {
            return (1.0, 1.0, false);
        }
        let cur = scene.get(n.id, prop).unwrap_or(1.0);
        let anim = store.is_animating(n.id, prop);
        let end = if anim { store.target(n.id, prop).unwrap_or(cur) } else { cur };
        (cur, end, anim)
    };
    let (pk, pe, pa) = sample(has_press, P_PRESS_SCALE);
    let (hk, he, ha) = sample(has_hover, P_HOVER_SCALE);
    let (gk, ge, ga) = sample(has_group, P_GROUP_SCALE);
    (pk * hk * gk, pe * he * ge, pa || ha || ga)
}

/// Whether this node's composed resting scale lands at `1.0` (excluding looping/settling scales
/// and exiting presence scales), so transient `ScaleMotion::Moving` animations settling to `1.0`
/// can hold resting grid alignment without jumping on `|sc - 1| <= 1e-5` or `Moving -> Still`.
#[allow(clippy::too_many_arguments)]
pub(super) fn own_scale_lands_at_one(
    store: &rune_motion::AnimationStore,
    id: NodeId,
    phase: rune_motion::Phase,
    own_loop_scaling: bool,
    scale_settling: bool,
    state_scale_end: f32,
    static_target: f32,
    loop_scale: Option<f32>,
    presence_scales: bool,
    prop_scale_anim: bool,
    presented_scale: f32,
) -> bool {
    if own_loop_scaling || scale_settling || (presence_scales && matches!(phase, rune_motion::Phase::Exiting { .. })) {
        return false;
    }
    let prop_end = if prop_scale_anim {
        store.target(id, prop::SCALE).unwrap_or(presented_scale)
    } else if presence_scales {
        store.target(id, prop::SCALE).unwrap_or(1.0)
    } else {
        presented_scale
    };
    let rest_k = static_target * state_scale_end * prop_end * loop_scale.unwrap_or(1.0);
    (rest_k - 1.0).abs() <= 1e-5
}

/// When `screen_units.screen_text` applies to a text element under a positive non-flight scale,
/// replaces `own_sc` with `1.0 / pinh_scale` so the element's own painted box, fill, border,
/// insets, glyphs, truncation, culling, and hit rect stay at 1x around its scaled `origin`
/// (`centre_to`), using `ScaleMotion::Still` so text never steps through live buckets or pops on
/// settle.
#[inline]
pub(super) fn resolve_screen_text_scale(
    n: &Node,
    screen_units: crate::el::ScreenScale,
    is_flight: bool,
    pinh_scale: f32,
    own_sc: f32,
    scale_motion: ScaleMotion,
) -> (bool, f32, f32, ScaleMotion) {
    resolve_screen_text_scale_at(n, screen_units, is_flight, pinh_scale, own_sc, scale_motion, 1.0)
}

/// Variant of [`resolve_screen_text_scale`] for scaled paint passes whose inherited scale includes
/// a target DPI factor `target_ratio = target_scale / env.scale`. Cancels only user zoom
/// (`pinh_scale / target_ratio`) so screen-unit text stays at `target_ratio` (1x points at
/// `target_scale`).
#[inline]
pub(super) fn resolve_screen_text_scale_at(
    n: &Node,
    screen_units: crate::el::ScreenScale,
    is_flight: bool,
    pinh_scale: f32,
    own_sc: f32,
    scale_motion: ScaleMotion,
    target_ratio: f32,
) -> (bool, f32, f32, ScaleMotion) {
    let sc = pinh_scale * own_sc;
    let eps = 1e-6 * target_ratio;
    if screen_units.screen_text && n.text().is_some() && !is_flight && target_ratio > 0.0 && sc > eps && pinh_scale > eps {
        (true, target_ratio / pinh_scale, target_ratio, ScaleMotion::Still)
    } else {
        (false, own_sc, sc, scale_motion)
    }
}

/// Whether a looping node's resting box is visible under its clip and viewport (`loop_vis`).
/// A slide may sweep wholly outside its clip, so visibility is judged at its resting place; a
/// counter-sliding child's resting rect already cancels its parent's slide, so we remove only
/// the net (self + parent) offset and test against the parent window's outer clip.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn loop_visible(
    nodes: &[Node],
    scene: &Scene,
    i: usize,
    counter_parent: Option<usize>,
    r: [f32; 4],
    clip: [f32; 4],
    pinh_clip: [f32; 4],
    vp: [f32; 4],
    filter_margin: f32,
    s: f32,
    node_turn: Option<Turn>,
    direct_shape_turn: bool,
) -> bool {
    let n = &nodes[i];
    let home = match n.looping.as_ref().map(|l| l.kind) {
        Some(rune_motion::LoopKind::Slide { .. } | rune_motion::LoopKind::SlideEased { .. } | rune_motion::LoopKind::SlidePaced { .. }) => {
            let mut o = scene.get(n.id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
            if let Some(p) = counter_parent {
                let po = scene.get(nodes[p].id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
                o.x += po.x;
                o.y += po.y;
            }
            [r[0] - o.x * s, r[1] - o.y * s, r[2] - o.x * s, r[3] - o.y * s]
        }
        _ => r,
    };
    match node_turn {
        None => clip[2] > clip[0] && clip[3] > clip[1]
            && home[2] > clip[0].max(vp[0] - filter_margin) && home[0] < clip[2].min(vp[2] + filter_margin)
            && home[3] > clip[1].max(vp[1] - filter_margin) && home[1] < clip[3].min(vp[3] + filter_margin),
        Some(t) if !t.is_singular() => {
            let lc = if direct_shape_turn { NO_CLIP } else { intersect(pinh_clip, clip) };
            let sh = t.bbox(home);
            let oc = t.outer_clip;
            lc[2] > lc[0] && lc[3] > lc[1] && oc[2] > oc[0] && oc[3] > oc[1]
                && home[2] > lc[0] - filter_margin && home[0] < lc[2] + filter_margin
                && home[3] > lc[1] - filter_margin && home[1] < lc[3] + filter_margin
                && sh[2] > oc[0].max(vp[0] - filter_margin) && sh[0] < oc[2].min(vp[2] + filter_margin)
                && sh[3] > oc[1].max(vp[1] - filter_margin) && sh[1] < oc[3].min(vp[3] + filter_margin)
        }
        Some(_) => false,
    }
}

