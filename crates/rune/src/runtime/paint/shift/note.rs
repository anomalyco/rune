//! Per-node `ShiftRec` classification recorded after painting a node (`note_painted`).

use crate::render::{KIND_LAYER, KIND_LAYER_END};

use super::*;

/// Populates `ShiftRec` for node `i` after it painted itself.
pub(in crate::runtime::paint::keep) fn note_painted(
    rt: &mut RuntimeCore,
    i: usize,
    info: ShiftNode,
    shape_flags: crate::runtime::paint::shape::ShapeEmitFlags,
) {
    let s = rt.env.scale;
    let n = &rt.tree.nodes[i];
    let cull = [
        info.screen_r[0] - info.m,
        info.screen_r[1] - info.m,
        info.screen_r[2] + info.m,
        info.screen_r[3] + info.m,
    ];
    let mut bounds = union_bounds(
        cull,
        [
            info.r[0].min(info.r[2]),
            info.r[1].min(info.r[3]),
            info.r[0].max(info.r[2]),
            info.r[1].max(info.r[3]),
        ],
    );
    bounds = union_bounds(bounds, info.rect_pt.map(|v| v * s));

    let has_round = n.vis.clip_radius.is_some() || n.vis.clip_corners.is_some();
    let c = rt.paint.inh_cold_of(&rt.paint.inh_scratch[i]);
    let common_ok = n.vis.cutouts.is_empty()
        && info.unmasked
        && !n.collapsing()
        && n.vis.clip.is_none_or(|f| f == [0.0; 4])
        && !(info.hover_owner && info.effective_opacity <= 0.001)
        && n.vis.cold.get().is_none_or(|c| c.mask.is_none() && c.motion_blur.is_none())
        && n.growth.is_none()
        && !(rt.paint.row_phase_pt_at(i) != 0.0
            && n.parent().is_none_or(|p| rt.tree.nodes[p].growth.is_none()))
        && !(n.virtual_list()
            && (rt.paint.row_dy_at(i) != 0.0 || rt.virtual_growth_origin(i) != 0.0))
        && c.scroll_dy_err.is_finite()
        && c.scroll_rigid_err.is_finite()
        && c.snap_phase_err.is_finite()
        && !(c.growth_bottom.is_some()
            && n.vis.cold.get().is_some_and(|v| v.growth_card.is_some()));

    let snapped_grid = (info.r[2] - info.r[0]).fract() == 0.0
        && (info.r[3] - info.r[1]).fract() == 0.0
        && info.r.iter().all(|&v| pixel_snap::quantize_px(v) == v);
    let mut shift_vis = common_ok
        && !shape_flags.unquantized_tri
        && info.can_snap
        && !info.gliding
        && (!info.isolate || info.visible)
        && (!has_round || (info.visible && snapped_grid))
        && n.vis.grid.is_none()
        && !(rt.paint.native_dot_cycles
            && n.vis.cold.get().is_some_and(|c| c.dot_cycle.is_some()))
        && !n.cold.get().is_some_and(|c| c.help_open)
        && !n.deferred_offscreen()
        && !matches!(n.text_layout(), Some(TextLayout::Paragraphs(p)) if p.waiting());
    let shift_off = common_ok
        && !info.isolate
        && (!has_round
            || (n.text().is_none()
                && info.r == info.screen_r
                && rt.paint.inh_cold_of(&rt.paint.inh_scratch[i]).rounded.is_none()));

    if info.visible
        && let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout())
    {
        let em = spec
            .spans
            .iter()
            .filter_map(|sp| sp.size)
            .fold(spec.style.size.max(spec.style.line_px()), f32::max);
        let bleed = spec.paint_bleed_pt() * s;
        let pad_x = 2.0 + bleed;
        let pad_y = 2.0 * em * s + 2.0 + bleed;
        let flow = laid.view();
        let full_w = flow.full_width();
        let full_h = text_height(spec, flow, s);
        let er = crate::runtime::paint::content::clip::expand_text_line_layout_x(
            n,
            rt.tree.tables.node_inset(n),
            info.r,
            1.0,
            s,
        );
        let tb = [
            er[0].min(info.r[2] - full_w) - pad_x,
            info.r[1].min(info.r[3] - full_h) - pad_y,
            er[2].max(info.r[0] + full_w) + pad_x,
            info.r[3].max(info.r[1] + full_h) + pad_y,
        ];
        bounds = union_bounds(bounds, tb);
    }

    let mut self_layer = false;
    let mut has_atlas_glyph = false;
    let mut has_outline_glyph = false;
    // Unboxed `Op::Rect` / `Op::RectGradient` shapes, expanded strokes, gradient meshes, and
    // off-grid local shape coordinates are classified in `push_shape` before adding world origin;
    // clean grid-quantized `Segment`/`Triangle` and grid-aligned view-boxed shapes shift rigidly.
    let start = rt.paint.keep.recs[i].inst_start as usize;
    let unboxed_shape = shape_flags.unshiftable && rt.instances.len() > start;
    for q in &rt.instances[start..] {
        let kind = q.params[1];
        if kind == KIND_LAYER_END {
            continue;
        }
        if kind == KIND_LAYER {
            self_layer = true;
            if !layers::shift_layer_ok(q) {
                shift_vis = false;
            }
        } else if kind == KIND_GLYPH {
            if q.radii[3] > 0.0 {
                has_outline_glyph = true;
            } else {
                has_atlas_glyph = true;
            }
        }
        bounds = union_bounds(bounds, reach(q));
    }
    let has_text_fade = n.text().is_some_and(|t| t.truncate_fade || t.cold.live.is_some());
    let inner_clip = n.vis.clip.is_some()
        || n.scroll.is_some()
        || has_round
        || n.elided.is_some()
        || has_text_fade
        || n.text().is_some_and(|t| t.truncate)
        || n.input.as_ref().is_some_and(|i| i.single_line);
    let has_press_oy = n.handlers.get().is_some_and(|h| h.press_offset.is_some())
        && rt.scene.get(n.id, crate::runtime::motion::props::P_PRESS_OY).unwrap_or(0.0) != 0.0;
    let sub_half_px_box =
        info.visible && (info.r[3] - info.r[1]) < 0.5 && (rt.instances.len() > start || inner_clip);
    let non_uniform_scroll = n.scroll.is_some()
        || rt.paint.row_dy_at(i) != 0.0
        || rt.virtual_child_sub_err(i) != 0.0
        || has_press_oy
        || sub_half_px_box;
    let mut flags = 0u16;
    if info.visible { flags |= ANY_SEEN; }
    if shift_vis { flags |= SHIFT_VIS; }
    if shift_off { flags |= SHIFT_OFF; }
    if inner_clip { flags |= INNER_CLIP; }
    if info.hover_owner { flags |= INNER_HOVER; }
    if info.group_hidden { flags |= INNER_GROUP_HIDDEN; }
    if self_layer { flags |= HAS_LAYER | SELF_LAYER; }
    if has_round { flags |= INNER_ROUND; }
    if has_text_fade { flags |= HAS_TEXT_FADE; }
    if unboxed_shape { flags |= HAS_UNBOXED_SHAPE; }
    if non_uniform_scroll { flags |= HAS_NON_UNIFORM_SCROLL_CHILD; }
    if has_atlas_glyph { flags |= HAS_ATLAS_GLYPH; }
    if has_outline_glyph { flags |= HAS_OUTLINE_GLYPH; }

    let contain = contain::classify_node(rt, i, info, c);
    let sr = &mut rt.paint.keep.shift[i];
    sr.bounds = bounds;
    sr.cull = cull;
    sr.flags = flags;
    sr.contain = contain;
}
