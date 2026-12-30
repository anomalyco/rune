//! Outlined slow-path and cold-branch pose, loop, scale, pixel-snap, and visibility helpers for
//! `RuntimeCore::build`.
//!
//! Moving infrequent per-node calculations out of line shrinks `RuntimeCore::build`'s stack frame,
//! register spills, machine-code size, and unwind tables while keeping the steady-state fast path
//! dense in the instruction cache.
use super::*;
use crate::runtime::paint::PaintSlotExt;
use crate::runtime::paint::inh::quantize_px_f64;

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct NodeLoopSample {
    #[doc(hidden)] pub has_loop: bool,
    #[doc(hidden)] pub lnow: f64,
    #[doc(hidden)] pub loop_value: Option<f32>,
    #[doc(hidden)] pub loop_held: bool,
    #[doc(hidden)] pub loop_still: bool,
    #[doc(hidden)] pub loop_scale: Option<f32>,
    #[doc(hidden)] pub own_loop_scaling: bool,
}

impl NodeLoopSample {
    #[inline]
    #[doc(hidden)] pub const fn none(t: f64, reduced_motion: bool) -> Self {
        Self {
            has_loop: false,
            lnow: t,
            loop_value: None,
            loop_held: reduced_motion,
            loop_still: reduced_motion,
            loop_scale: None,
            own_loop_scaling: false,
        }
    }
}

#[doc(hidden)] pub struct MovingSnapArgs<'a> {
    #[doc(hidden)] pub row_h: f32,
    #[doc(hidden)] pub exact_snap: bool,
    #[doc(hidden)] pub unscaled: bool,
    #[doc(hidden)] pub is_flight: bool,
    #[doc(hidden)] pub flight_dest_none: bool,
    #[doc(hidden)] pub has_children: bool,
    #[doc(hidden)] pub rest: Option<MRect>,
    #[doc(hidden)] pub size_frac: [Option<f32>; 2],
    #[doc(hidden)] pub off_d_rest: [f32; 2],
    #[doc(hidden)] pub off_d_now: [f32; 2],
    #[doc(hidden)] pub off_travel: [f32; 2],
    #[doc(hidden)] pub parent_off_shift: [f32; 2],
    #[doc(hidden)] pub parent_off_travel: [f32; 2],
    #[doc(hidden)] pub pinh: &'a Inh,
    #[doc(hidden)] pub pcold: &'a InhCold,
    #[doc(hidden)] pub s: f32,
    #[doc(hidden)] pub rigid: [f32; 2],
    #[doc(hidden)] pub eff_shift: [f32; 2],
    #[doc(hidden)] pub r_paint_exact: &'a mut [f32; 4],
    #[doc(hidden)] pub sp_unscaled_px: [f32; 4],
    #[doc(hidden)] pub raw_edges: [f32; 4],
    #[doc(hidden)] pub press_off_by: [f32; 2],
    #[doc(hidden)] pub frac_rest_edges: Option<[f32; 4]>,
    #[doc(hidden)] pub self_origin_px: [f32; 2],
    #[doc(hidden)] pub self_delta_px: [f32; 2],
    #[doc(hidden)] pub cap_thin: bool,
    #[doc(hidden)] pub snap_layer: u32,
    #[doc(hidden)] pub sc: f32,
    #[doc(hidden)] pub marquee_snap: bool,
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn sample_node_loop_cold(
    track: &rune_motion::LoopTrack,
    scene: &Scene,
    n: &Node,
    clock: f64,
    reduced_motion: bool,
    own: &mut f32,
    hit_own: &mut f32,
) -> NodeLoopSample {
    let lnow = scene.store().node_time(n.id);
    let loop_value = Some(track.sample_at(lnow, clock, reduced_motion));
    // Reduced motion holds a loop that isn't essential (`LoopTrack::held`), and a finished finite
    // track rests at its end pose (`LoopTrack::has_ended`); neither changes with time once still,
    // so a loop-only step needn't draw it.
    let loop_held = track.held(reduced_motion);
    let loop_still = track.held_still(lnow, reduced_motion) || track.has_ended(lnow);
    if fades(n.looping.as_deref().copied())
        && let Some(v) = loop_value
    {
        *own *= v;
        *hit_own *= v;
    }
    let loop_scale = track.scale(lnow, reduced_motion);
    let own_loop_scaling = loop_scale.is_some() && !loop_still && track.active(lnow);
    NodeLoopSample {
        has_loop: true,
        lnow,
        loop_value,
        loop_held,
        loop_still,
        loop_scale,
        own_loop_scaling,
    }
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn update_static_scale_cold(
    paint: &mut paint_state::PaintState,
    node_id: NodeId,
    p_scale_target: Option<f32>,
    tracked_scale: f32,
    t: f64,
    settled: bool,
    has_live_scale: bool,
) -> bool {
    if let Some(target) = p_scale_target {
        paint
            .static_scales
            .or_insert()
            .insert(node_id, ScaleSettle::Still(target));
        false
    } else if tracked_scale != 1.0
        || has_live_scale
        || paint.static_scales.get().is_some_and(|scales| scales.contains_key(&node_id))
    {
        pose::step_static_scale(
            paint.static_scales.or_insert(),
            &mut paint.scale_frame,
            node_id,
            tracked_scale,
            t,
            settled,
            has_live_scale,
        )
    } else {
        false
    }
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn motion_blur_margin_cold(n: &Node, sc: f32, s: f32) -> f32 {
    let base = n
        .vis
        .cold
        .get()
        .and_then(|c| c.motion_blur.as_deref())
        .map_or(0.0, |m| m.max_radius());
    let live_cap = if base == 0.0
        && n.cold.get().is_some_and(|c| {
            c.live.iter().any(|b| {
                matches!(
                    b.property,
                    crate::live::Property::MotionBlur | crate::live::Property::MotionBlurAffine
                )
            })
        }) {
        crate::el::motion::MotionBlur::NONE.max_radius()
    } else {
        base
    };
    let mb = (live_cap * sc * s).min(crate::el::motion::MAX_MOTION_BLUR_RADIUS) * 0.5;
    let re = n.vis.cold.rare_extra_get().and_then(|e| e.render_effect.as_deref()).map_or(0.0, |c| {
        let r = c.scaled(sc * s).reach_px();
        r[0].max(r[1]).max(r[2]).max(r[3])
    });
    mb + re
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn flight_frame_cold(
    scene: &Scene,
    n: &Node,
    p: &rune_motion::Presented,
    own_sc: f32,
    row_h: f32,
    dest: pose::FlightDest,
    rests: Option<&mut Vec<(NodeId, [f32; 4])>>,
) -> [f32; 4] {
    pose::flight_frame(scene, n, p, own_sc, row_h, dest, rests)
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn flight_cover_cold(
    launches: &flights::Launches,
    node_id: NodeId,
    n: &Node,
    local_size: (f32, f32),
    rect_pt: [f32; 4],
    sc: f32,
) -> Option<(f32, [f32; 2])> {
    pose::flight_cover(launches, node_id, n, local_size, rect_pt, sc)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn apply_offset_snap_cold(
    scene: &Scene,
    node_id: NodeId,
    has_above: bool,
    off_now: rune_motion::Vec2,
    s: f32,
    off_d_rest: &mut [f32; 2],
    off_d_now: &mut [f32; 2],
    off_travel: &mut [f32; 2],
) {
    let off_anim = scene.store().is_animating(node_id, prop::OFFSET);
    let (d_rest, d_origin, travel) = if !off_anim || has_above {
        let d = [
            pixel_snap::offset_delta_px(off_now.x, s),
            pixel_snap::offset_delta_px(off_now.y, s),
        ];
        (d, d, [0.0; 2])
    } else {
        let off_target = scene
            .store()
            .target(node_id, prop::OFFSET)
            .unwrap_or(off_now);
        let off_origin = scene
            .store()
            .origin(node_id, prop::OFFSET)
            .unwrap_or(off_now);
        (
            [
                pixel_snap::offset_delta_px(off_target.x, s),
                pixel_snap::offset_delta_px(off_target.y, s),
            ],
            [
                pixel_snap::offset_delta_px(off_origin.x, s),
                pixel_snap::offset_delta_px(off_origin.y, s),
            ],
            [
                (off_now.x - off_origin.x) * s,
                (off_now.y - off_origin.y) * s,
            ],
        )
    };
    for a in 0..2 {
        off_d_rest[a] += d_rest[a];
        off_d_now[a] += d_origin[a];
        off_travel[a] += travel[a];
    }
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn store_self_origin_delta_cold(
    buf: &mut Vec<([f32; 2], [f32; 2])>,
    n_nodes: usize,
    i: usize,
    state: ([f32; 2], [f32; 2]),
) {
    if buf.is_empty() {
        buf.resize(n_nodes, ([0.0; 2], [0.0; 2]));
    }
    buf[i] = state;
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn store_offset_snap_now_cold(
    buf: &mut Vec<Option<([f32; 2], [f32; 2])>>,
    n_nodes: usize,
    i: usize,
    val: ([f32; 2], [f32; 2]),
) {
    if buf.is_empty() {
        buf.resize(n_nodes, None);
    }
    buf[i] = Some(val);
}

#[inline(never)]
#[doc(hidden)] pub fn snap_moving_node(
    pixel_snap: &mut pixel_snap::Glides,
    sctx: scene_access::SceneReadCtx<'_>,
    n: &Node,
    p: &rune_motion::Presented,
    a: MovingSnapArgs<'_>,
) -> ([f32; 4], Option<pixel_snap::Parent>) {
    let scene = sctx.scene;
    let snap_px = |v: f32| grid(v, a.s) * a.s;
    let growth_row = a.row_h >= 0.0;
    let mut frac_applied = false;
    // Launches use their children's scroll grid; rounding twice can flip a baseline by a pixel.
    let motion = if a.exact_snap
        && a.unscaled
        && (!a.is_flight || (a.flight_dest_none && a.has_children && pixel_snap::frames(&n.vis)))
        && n.above.is_none()
        && let (Some(rest_key), Some((exact_rest, rest_y64))) =
            (a.rest, scene_access::exact_rest_with_y_f64(sctx, n.id))
    {
        let rf = pose::rest_size_frac(scene, n, a.size_frac);
        let rsz = [
            exact_rest.w * rf[0].unwrap_or(1.0),
            exact_rest.h * rf[1].unwrap_or(1.0),
        ];
        let rest_x = (a.off_d_rest[0] == 0.0).then(|| {
            let rx = pose::apply_size_frac(rest_key.edges(), n.vis.origin, rf);
            let x0 = rx[0] + a.pinh.dx;
            let mut x1 = rx[2] + a.pinh.dx;
            let tx = grid(rsz[0], a.s);
            if ((x1 - x0) - tx).abs() * a.s < 1.0 / 32.0 {
                x1 = x0 + tx;
            }
            [snap_px(x0), snap_px(x1)]
        });
        frac_applied = true;
        let r_rest_paint = scroll_pose::paint_exact_rect(
            exact_rest,
            rest_y64,
            rest_x,
            [a.pinh.dx, a.pinh.dy],
            -1.0,
            n.vis.origin,
            rf,
            rsz,
            a.off_d_rest,
            a.pinh.rigid[1],
            a.pcold.scroll_dy_err,
            a.pcold.scroll_rigid_err,
            a.rigid[1],
            a.pcold.in_scroll,
            a.pcold.snap_phase_exact,
            a.s,
        );
        // Quantize scroll-subtree vertical displacement separately from `r_rest_paint` so
        // centered children whose resting top differs by half a 1/64 px quantum share the exact
        // same `by0` instead of straddling a rounding boundary during motion.
        if a.pcold.in_scroll
            && a.s > 0.0
            && a.s.is_finite()
            && let Some((exact_now, now_y64, _)) = scene_access::exact_scroll_pose(sctx, n.id)
        {
            let h_now = if growth_row { f64::from(a.row_h) } else { f64::from(exact_now.h) };
            let h_rest = f64::from(exact_rest.h);
            let s64 = f64::from(a.s);
            let (dy0, dy1, h_now_eff) = if a.size_frac[1].is_none() && rf[1].is_none() {
                let dy0 = now_y64 - rest_y64;
                (dy0, dy0 + (h_now - h_rest), h_now)
            } else {
                let (ny0, ny1) = scroll_pose::apply_size_frac_y64(
                    now_y64,
                    now_y64 + h_now,
                    n.vis.origin,
                    a.size_frac[1],
                );
                let (ry0, ry1) = scroll_pose::apply_size_frac_y64(
                    rest_y64,
                    rest_y64 + h_rest,
                    n.vis.origin,
                    rf[1],
                );
                let h_eff = if a.size_frac[1].is_some() { ny1 - ny0 } else { h_now };
                (ny0 - ry0, ny1 - ry1, h_eff)
            };
            let dy0_px = dy0 * s64;
            let dy1_px = dy1 * s64;
            let h_now_px = h_now_eff * s64;
            if dy0_px.is_finite() && dy1_px.is_finite() && (!growth_row || h_now_px.is_finite()) {
                let by0 = quantize_px_f64(dy0_px);
                let y0_px = r_rest_paint[1] + by0;
                a.r_paint_exact[1] = y0_px;
                a.r_paint_exact[3] = if growth_row {
                    y0_px + quantize_px_f64(h_now_px)
                } else {
                    r_rest_paint[3] + quantize_px_f64(dy1_px)
                };
            }
        }
        Some(pixel_snap::motion_from_px(
            *a.r_paint_exact,
            r_rest_paint,
            rest_key,
            growth_row,
        ))
    } else if !a.exact_snap
        && a.unscaled
        && !a.is_flight
        && n.above.is_none()
        && let Some(rest_key) = a.rest
    {
        let rf = pose::rest_size_frac(scene, n, a.size_frac);
        let exact_rest = scene_access::exact_rest(sctx, n.id).unwrap_or(rest_key);
        let rsz = [
            exact_rest.w * rf[0].unwrap_or(1.0),
            exact_rest.h * rf[1].unwrap_or(1.0),
        ];
        let rx = pose::apply_size_frac(rest_key.edges(), n.vis.origin, rf);
        let mut rest_pt = [
            rx[0] + a.pinh.dx,
            rx[1] + a.pinh.dy,
            rx[2] + a.pinh.dx,
            rx[3] + a.pinh.dy,
        ];
        for (axis, target) in rsz.into_iter().enumerate() {
            let t = grid(target, a.s);
            if ((rest_pt[axis + 2] - rest_pt[axis]) - t).abs() * a.s < 1.0 / 32.0 {
                rest_pt[axis + 2] = rest_pt[axis] + t;
            }
        }
        frac_applied = true;
        Some(pixel_snap::motion_from_px(
            *a.r_paint_exact,
            rest_pt.map(snap_px),
            rest_key,
            growth_row,
        ))
    } else {
        pixel_snap::motion(p, a.rest, a.s, n.above.is_some(), growth_row)
    };
    let motion = pixel_snap::with_offset_motion(motion, a.raw_edges, a.press_off_by, a.s);
    let motion = if !frac_applied && let Some(re) = a.frac_rest_edges {
        pixel_snap::with_frac_motion(motion, a.raw_edges, re, a.s)
    } else {
        motion
    };
    let raw = if a.unscaled {
        *a.r_paint_exact
    } else {
        a.sp_unscaled_px
    };
    let snap_ctx = pixel_snap::RigidSnap {
        rigid: a.rigid,
        shift: a.eff_shift,
        rigid_gliding: a.pcold.rigid_gliding,
        self_origin: a.self_origin_px,
        self_delta: a.self_delta_px,
        off_d_rest: a.off_d_rest,
        off_d_now: a.off_d_now,
        off_travel: a.off_travel,
        parent_off_shift: a.parent_off_shift,
        parent_off_travel: a.parent_off_travel,
        cap_thin: a.cap_thin,
    };
    pixel_snap.snapped(
        n.id,
        motion,
        (*a.r_paint_exact, raw),
        snap_ctx,
        (a.snap_layer, a.sc),
        a.pcold.snap_parent.filter(|_| !a.marquee_snap),
    )
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn apply_hairline_and_growth_card_cold(
    n: &Node,
    r_paint_exact: [f32; 4],
    growth_bottom: Option<f32>,
    sc: f32,
    s: f32,
    r: &mut [f32; 4],
    r_exact: &mut [f32; 4],
) -> (f32, bool, f32) {
    let Some(cold) = n.vis.cold.get() else {
        return (1.0, false, r[3]);
    };
    let hairline_alpha = if cold.hairline {
        let (hr, a) = pixel_snap::hairline(*r, r_paint_exact);
        *r = hr;
        a
    } else {
        1.0
    };
    let unclamped_r3 = r[3];
    if let Some([inset_b, min_h]) = cold.growth_card
        && !n.instant_changes()
        && let Some(gb) = growth_bottom
    {
        let target_b = (gb - inset_b * sc * s).max(r[1] + min_h * sc * s);
        if r[3] > target_b + 0.5 && target_b >= r[1] {
            r[3] = target_b;
            r_exact[3] = target_b;
        }
        return (hairline_alpha, gb >= r[1], unclamped_r3);
    }
    (hairline_alpha, false, unclamped_r3)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn turned_node_visible_cold(
    t: Turn,
    has_direct_shape_turn: bool,
    pinh_clip: [f32; 4],
    clip: [f32; 4],
    r: [f32; 4],
    screen_r: [f32; 4],
    vp: [f32; 4],
    m: f32,
) -> bool {
    if t.is_singular() {
        return false;
    }
    let lc = if has_direct_shape_turn {
        NO_CLIP
    } else {
        intersect(pinh_clip, clip)
    };
    let oc = t.outer_clip;
    lc[2] > lc[0]
        && lc[3] > lc[1]
        && oc[2] > oc[0]
        && oc[3] > oc[1]
        && r[2] >= lc[0] - m
        && r[0] <= lc[2] + m
        && r[3] >= lc[1] - m
        && r[1] <= lc[3] + m
        && screen_r[2] >= oc[0].max(vp[0]) - m
        && screen_r[0] <= oc[2].min(vp[2]) + m
        && screen_r[3] >= oc[1].max(vp[1]) - m
        && screen_r[1] <= oc[3].min(vp[3]) + m
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn in_cache_paint_visible_cold(
    n: &Node,
    inset: [f32; 4],
    r: [f32; 4],
    w: f32,
    h: f32,
    sc: f32,
    s: f32,
    clip: [f32; 4],
    filter_margin: f32,
    direct_shape_turn: Option<(f32, [f32; 2])>,
) -> bool {
    let cr = direct_shape_turn.map_or_else(
        || paint_content::clip::expand_text_line_layout_x(n, inset, r, sc, s),
        |(angle, pivot)| {
            Turn::from_layer(
                crate::render::LayerTransform::Rotate { angle, pivot },
                [r[0], r[1], w, h],
                NO_CLIP,
            )
            .bbox(r)
        },
    );
    cr[2] >= clip[0] - filter_margin - 2.0
        && cr[0] <= clip[2] + filter_margin + 2.0
        && cr[3] >= clip[1] - filter_margin - 2.0
        && cr[1] <= clip[3] + filter_margin + 2.0
}

/// Keeps an animating in-scroll node on the moving-snap path when `Scene::rest` returns `None`
/// early because `snap_rect(shown)` equals `snap_rect(rest)` while the unrounded vertical
/// displacement still quantizes to a non-zero `1/64 px` step.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn in_scroll_rest_fallback(sctx: scene_access::SceneReadCtx<'_>, id: NodeId, s: f32) -> Option<MRect> {
    if !s.is_finite() || s <= 0.0 {
        return None;
    }
    let (exact_rest, rest_y64) = scene_access::exact_rest_with_y_f64(sctx, id)?;
    let now_y64 = scene_access::exact_y_f64(sctx, id)?;
    let dy_px = (now_y64 - rest_y64) * f64::from(s);
    (dy_px.is_finite() && quantize_px_f64(dy_px) != 0.0)
        .then(|| rune_motion::snap::snap_rect(exact_rest, s))
}
