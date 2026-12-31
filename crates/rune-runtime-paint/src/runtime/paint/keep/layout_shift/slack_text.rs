//! Stationary slack-width text leaf reuse (`ddx == 0.0`, `cur_drawn[2] != old_drawn[2]`):
//! validates pure transparent LTR `Align::Start` un-elided text leaves and computes bit-exact
//! snapped `ShiftRec::{bounds, cull}` matching `shift::note_painted`.

use super::*;
use crate::runtime::paint::PaintSlotExt;

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct SlackTextPatch {
    #[doc(hidden)] pub new_drawn_w: f32,
    #[doc(hidden)] pub new_bounds: [f32; 4],
    #[doc(hidden)] pub new_cull: [f32; 4],
    #[doc(hidden)] pub ink_bounds: [f32; 4],
    #[doc(hidden)] pub inst_bounds: Option<[f32; 4]>,
}

/// Validates stationary slack-width reuse for a single pure transparent LTR `Align::Start`
/// un-elided text leaf, returning bit-exact snapped `ShiftRec::{bounds, cull}` matching
/// `shift::note_painted` and the actual emitted instance reach bounds.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn check_slack_text_leaf(
    rt: &RuntimeCore,
    i: usize,
    r: PaintRec,
    sr: shift::ShiftRec,
    p0: &rune_motion::Presented,
    rect_pt0: [f32; 4],
    old_drawn0: [f32; 4],
    cur_drawn0: [f32; 4],
    sr0: [f32; 4],
    pinh: &Inh,
    pcold: &InhCold,
    old_ent_sp: Option<pixel_snap::Parent>,
    vis_clip: [f32; 4],
    s: f32,
) -> Option<SlackTextPatch> {
    if (r.range_mask & RANGE_HIT_ANY) != 0
        || (sr.flags & shift::ANY_SEEN) == 0
        || !r.layout_vis()
        || (sr.flags
            & (shift::HAS_LAYER
                | shift::SELF_LAYER
                | shift::INNER_ROUND
                | shift::HAS_TEXT_FADE
                | shift::HAS_UNBOXED_SHAPE
                | shift::HAS_OUTLINE_GLYPH))
            != 0
        || cur_drawn0[2] <= 0.0
        || old_drawn0[2] <= 0.0
        || r.text_elided()
    {
        return None;
    }
    let n = rt.tree.node(i);
    if n.input.is_some()
        || n.scroll.is_some()
        || n.material.is_some()
        || n.native_view.is_some()
        || n.vis_flags.cache()
        || n.vis_flags.raise()
        || n.vis_flags.hover_group()
        || n.focus.get().is_some()
        || n.handlers.get().and_then(|h| h.rare_get()).is_some_and(|r| r.hit_slop != [0.0; 4])
        || !n.in_flow()
        || n.vis.fill.a != 0.0
        || n.vis.border_width() > 0.0
        || n.vis.hover().a != 0.0
        || n.vis.press().a != 0.0
        || n.vis.cold.get().is_some()
        || n.elided.is_some()
        || n.flow() != crate::el::Flow::Ltr
    {
        return None;
    }
    let (Some(spec), Some(laid)) = (n.text(), n.text_layout()) else {
        return None;
    };
    if spec.wrap
        || spec.truncate_fade
        || spec.align != crate::el::Align::Start
        || !matches!(laid, TextLayout::Single(_) | TextLayout::Custom(_))
    {
        return None;
    }
    let flow = laid.view();
    if flow.flow() != crate::el::Flow::Ltr {
        return None;
    }
    if let Some(tc) = spec.cold.get()
        && (tc.live.is_some()
            || !tc.line_fills.is_empty()
            || !tc.line_layouts.is_empty()
            || tc.text_path.is_some()
            || tc.text_gradient.is_some()
            || tc.text_columns.is_active()
            || tc.text_indent < 0.0
            || tc.trailing_last_line.is_some()
            || tc.ellipsis_el.is_some()
            || tc.positioned.is_some()
            || !tc.inline_boxes.is_empty()
            || !tc.inline_anchors.is_empty()
            || !tc.line_widgets.is_empty()
            || tc
                .blocks
                .iter()
                .any(|&b| b != crate::edit::Block::Paragraph))
    {
        return None;
    }
    let raw_ins = rt.node_inset(n);
    let ins_x = (raw_ins[0] + raw_ins[2]) * s;
    let full_w = flow.full_width();
    let laid_out = (rt.node_w(n) - raw_ins[0] - raw_ins[2]).max(0.0) * s;
    let old_box_w = (old_drawn0[2] * s - ins_x).max(0.0);
    let new_box_w = (cur_drawn0[2] * s - ins_x).max(0.0);
    if full_w > 0.0 && (laid_out <= 0.0 || full_w > laid_out.min(old_box_w).min(new_box_w)) {
        return None;
    }
    if rt.paint.pixel_snap.or_init().node_gliding(n.id)
        || old_ent_sp.is_some_and(|sp| sp.left_moving())
        || pcold.snap_parent.is_some_and(|sp| sp.left_moving())
    {
        return None;
    }
    let rx = pixel_snap::quantize_px(pinh.rigid[0] * s);
    let ry = inh::quantize_rigid_y(
        pinh.rigid[1],
        pcold.scroll_rigid_err,
        pcold.snap_phase,
        pcold.snap_phase_err,
        s,
    );
    let eff = [(rx + 0.5).floor(), (ry + 0.5).floor()];
    let r_paint_exact = if pcold.in_scroll {
        let mut raw_edges = p0.rect.edges();
        raw_edges[0] += pinh.dx;
        raw_edges[2] += pinh.dx;
        raw_edges[1] += pinh.dy;
        raw_edges[3] += pinh.dy;
        let row_h = rt.paint.row_h_at(i);
        if row_h >= 0.0 {
            raw_edges[3] = raw_edges[1] + row_h;
        }
        let sp = crate::runtime::paint::build::scroll_pose::resolve_scroll_pose_y(
            rt.scene_ctx(),
            n.id,
            None,
            sr0,
            raw_edges.map(|v| grid(v, s) * s),
            [pinh.dx, pinh.dy],
            row_h,
            n.vis.origin,
            [None, None],
            { let (w, h) = rt.node_size(n); [w, h] },
            [0.0; 2],
            pinh,
            1.0,
            pcold,
            ry,
            None,
            1.0,
            1.0,
            true,
            false,
            false,
            s,
        );
        sp.r_paint_exact
    } else {
        sr0
    };
    let old_r_paint_exact = [
        r_paint_exact[0],
        r_paint_exact[1],
        grid(old_drawn0[0] + old_drawn0[2], s) * s,
        r_paint_exact[3],
    ];
    let (old_r, old_rest) = pixel_snap::snap_with_shift(
        old_r_paint_exact,
        [0.0; 4],
        [rx, ry],
        eff,
        old_ent_sp.map(|sp| sp.rest()),
        |_, c| c,
    );
    let (new_r, new_rest) = pixel_snap::snap_with_shift(
        r_paint_exact,
        [0.0; 4],
        [rx, ry],
        eff,
        pcold.snap_parent.map(|sp| sp.rest()),
        |_, c| c,
    );
    let (old_at, new_at) = (old_rest.at(), new_rest.at());
    if old_r[0].to_bits() != new_r[0].to_bits()
        || old_r[1].to_bits() != new_r[1].to_bits()
        || old_r[3].to_bits() != new_r[3].to_bits()
        || old_at[0].to_bits() != new_at[0].to_bits()
        || old_at[1].to_bits() != new_at[1].to_bits()
        || old_at[3].to_bits() != new_at[3].to_bits()
    {
        return None;
    }

    // Recompute ShiftRec::{cull, bounds} bit-identically to `shift::note_painted`.
    let bleed = spec.paint_bleed_pt() * s;
    let m = pcold.blur * s * 3.0 + bleed + 2.0;
    let new_cull = [sr0[0] - m, sr0[1] - m, sr0[2] + m, sr0[3] + m];
    let cur_vp = rt.paint.keep.or_init().vp;
    if !(vis_clip[2] > vis_clip[0]
        && vis_clip[3] > vis_clip[1]
        && sr0[2] >= vis_clip[0].max(cur_vp[0]) - m
        && sr0[0] <= vis_clip[2].min(cur_vp[2]) + m
        && sr0[3] >= vis_clip[1].max(cur_vp[1]) - m
        && sr0[1] <= vis_clip[3].min(cur_vp[3]) + m)
    {
        return None;
    }
    let mut new_bounds = shift::union_bounds(
        new_cull,
        [
            new_r[0].min(new_r[2]),
            new_r[1].min(new_r[3]),
            new_r[0].max(new_r[2]),
            new_r[1].max(new_r[3]),
        ],
    );
    new_bounds = shift::union_bounds(new_bounds, rect_pt0.map(|v| v * s));
    let em = spec
        .spans
        .iter()
        .filter_map(|sp| sp.size)
        .fold(spec.style.size.max(spec.style.line_px()), f32::max);
    let pad_x = 2.0 + bleed;
    let pad_y = 2.0 * em * s + 2.0 + bleed;
    let full_h = text_height(spec, flow, s);
    let tb = [
        new_r[0].min(new_r[2] - full_w) - pad_x,
        new_r[1].min(new_r[3] - full_h) - pad_y,
        new_r[2].max(new_r[0] + full_w) + pad_x,
        new_r[3].max(new_r[1] + full_h) + pad_y,
    ];
    new_bounds = shift::union_bounds(new_bounds, tb);
    let ins = raw_ins.map(|v| v * s);
    let eo = new_rest.unshifted_exact_off();
    let (zr_x0, zr_y0, zr_y1) = (new_r[0] + eo[0], new_r[1] + eo[1], new_r[3] + eo[1]);
    let eo_y = r_paint_exact[1] - new_r[1];
    let text_x0 = new_r[0].min(r_paint_exact[0]).min(zr_x0) + ins[0];
    let text_x1 = new_r[0].max(r_paint_exact[0]).max(zr_x0) + ins[0] + full_w;
    let text_y0_lo = new_r[1].min(r_paint_exact[1]).min(zr_y0) + ins[1];
    let text_y0_hi = new_r[1].max(r_paint_exact[1]).max(zr_y0) + ins[1];
    let text_y1_lo = (new_r[3] + eo_y.min(0.0)).min(zr_y1) - ins[3];
    let text_y1_hi = (new_r[3] + eo_y.max(0.0)).max(zr_y1) - ins[3];
    let mut ink_bounds = [
        text_x0 - pad_x,
        text_y0_lo.min(text_y1_lo - full_h) - pad_y,
        text_x1 + pad_x,
        text_y1_hi.max(text_y0_hi + full_h) + pad_y,
    ];

    let k = rt.paint.keep.or_init();
    let prev_inst = r.inst(&k.prev_rec_extras);
    let mut inst_bounds: Option<[f32; 4]> = None;
    if prev_inst[0] < prev_inst[1] {
        // Every emitted instance's `shift::reach(q)` was already unioned into `sr.bounds` by
        // `shift::note_painted`. When `sr.bounds` is already enclosed by both `new_bounds` and
        // `ink_bounds` (with strict or non-zero bit-identical edges so `f32::{min,max}` cannot
        // flip signed zero), both unions are bit-identical and `inside(ink_bounds, ...)` already
        // guarantees `inside(inst_bounds, ...)` with zero 128-byte `Instance` reads.
        let min_covers = |nb: f32, sb: f32| nb < sb || (nb != 0.0 && nb.to_bits() == sb.to_bits());
        let max_covers = |nb: f32, sb: f32| nb > sb || (nb != 0.0 && nb.to_bits() == sb.to_bits());
        let encloses = |outer: [f32; 4], inner: [f32; 4]| {
            min_covers(outer[0], inner[0])
                && min_covers(outer[1], inner[1])
                && max_covers(outer[2], inner[2])
                && max_covers(outer[3], inner[3])
        };
        let enclosed = encloses(new_bounds, sr.bounds) && encloses(ink_bounds, sr.bounds);
        if enclosed {
            #[cfg(debug_assertions)]
            {
                let (mut exp_bounds, mut exp_ink) = (new_bounds, ink_bounds);
                for q in &k.instances[prev_inst[0] as usize..prev_inst[1] as usize] {
                    if q.kind() == Some(crate::render::Kind::LayerEnd) {
                        continue;
                    }
                    let rq = shift::reach(q);
                    exp_bounds = shift::union_bounds(exp_bounds, rq);
                    exp_ink = shift::union_bounds(exp_ink, rq);
                }
                debug_assert_eq!(
                    new_bounds.map(f32::to_bits),
                    exp_bounds.map(f32::to_bits),
                    "slack_text O(1) bounds fast path must match instance reach union bit-for-bit"
                );
                debug_assert_eq!(
                    ink_bounds.map(f32::to_bits),
                    exp_ink.map(f32::to_bits),
                    "slack_text O(1) ink_bounds fast path must match instance reach union bit-for-bit"
                );
            }
        } else {
            for q in &k.instances[prev_inst[0] as usize..prev_inst[1] as usize] {
                if q.kind() == Some(crate::render::Kind::LayerEnd) {
                    continue;
                }
                let rq = shift::reach(q);
                new_bounds = shift::union_bounds(new_bounds, rq);
                inst_bounds = Some(match inst_bounds {
                    Some(b) => shift::union_bounds(b, rq),
                    None => rq,
                });
            }
            if let Some(ib) = inst_bounds {
                ink_bounds = shift::union_bounds(ink_bounds, ib);
            }
        }
    }
    Some(SlackTextPatch {
        new_drawn_w: cur_drawn0[2],
        new_bounds,
        new_cull,
        ink_bounds,
        inst_bounds,
    })
}
