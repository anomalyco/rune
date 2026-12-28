//! Outlined cold and slow-path helpers for the isolated scaled paint walk (`walk` and `node`).
//!
//! Keeps rare per-node branches (hidden suppression, sticky fade/reveal/band clamping, anchored
//! overlays, raised-layer reopening, flights, offscreen subtree certification, motion-blur
//! margins, turned layers, masks, focus-ring/outline margins, focused carets, color filters,
//! soft-fade packing, truncated-text clipping, child clip fading, row-fold feathering,
//! flight-cover rebasing, and non-default `InhCold` writes) out of line so
//! `paint_isolated_nodes_inner` and `paint_isolated_node` stay compact and avoid the `280 B`
//! `InhCold` stack spill on the hot path.

use super::*;
use crate::runtime::paint::PaintSlotExt;
#[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
use crate::runtime::paint::paint_ext::PaintStateKeepStubRuntimeExt;
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use crate::runtime::paint::paint_ext::PaintStateSlideExt;
use crate::runtime::paint::paint_ext::{
    PaintBuildColdCoreExt, PaintBuildColdStickyCoreExt, PaintBuildFinishCoreExt,
    PaintBuildLayersScrollFadeBlurCoreExt, PaintContentClipCoreExt,
};

pub(super) struct FlightInhCtx {
    pub(super) i: usize,
    pub(super) node_id: NodeId,
    pub(super) node_parent: Option<usize>,
    pub(super) lifted: bool,
    pub(super) presented_y: f32,
    pub(super) s: f32,
    pub(super) target_scale: f32,
}

pub(super) struct OffscreenCullCtx {
    pub(super) i: usize,
    pub(super) end: usize,
    pub(super) empty_clip: bool,
    pub(super) clipped_cull: bool,
    pub(super) unclipped_cull: bool,
    pub(super) clip_gap: f32,
    pub(super) screen_gap: f32,
    pub(super) base_bleed: f32,
    pub(super) scale_px: f32,
    pub(super) screen_units: crate::el::ScreenScale,
}

pub(super) struct IsolatedTurnCtx<'a> {
    pub(super) i: usize,
    pub(super) subtree_key: Option<&'a str>,
    pub(super) rotate: f32,
    pub(super) press_xy: Option<[f32; 2]>,
    pub(super) snap_disabled: bool,
    pub(super) snap_aligned: bool,
    pub(super) r_exact: [f32; 4],
    pub(super) rect_pt: [f32; 4],
    pub(super) centre_to: [f32; 2],
    pub(super) flight_dest: Option<pose::FlightDest>,
    pub(super) is_flight: bool,
    pub(super) sc: f32,
    pub(super) parent_turn: u32,
}

pub(super) struct TurnClips<'a> {
    pub(super) pinh_clip0: &'a mut [f32; 4],
    pub(super) clip: &'a mut [f32; 4],
    pub(super) fade: &'a mut [f32; 4],
    pub(super) fade_origin: &'a mut [f32; 4],
    pub(super) rounded: &'a mut Option<([f32; 4], [f32; 4])>,
}

pub(super) struct IsolatedTurnOut {
    pub(super) can_snap: bool,
    pub(super) r: [f32; 4],
    pub(super) hairline_alpha: f32,
    pub(super) w: f32,
    pub(super) h: f32,
    pub(super) screen_r: [f32; 4],
    pub(super) own_turn: Option<crate::render::LayerTransform>,
    pub(super) node_turn: Option<Turn>,
    pub(super) turn_index: u32,
    pub(super) turned_layer_idx: Option<usize>,
}

pub(super) struct ChildClipFadeCtx {
    pub(super) i: usize,
    pub(super) f: [f32; 4],
    pub(super) rect_pt: [f32; 4],
    pub(super) r_exact: [f32; 4],
    pub(super) r: [f32; 4],
    pub(super) w: f32,
    pub(super) h: f32,
    pub(super) sc: f32,
    pub(super) unscaled: bool,
    pub(super) bottom: f32,
    pub(super) allow_layer: bool,
    pub(super) in_cache: bool,
    pub(super) rounded: Option<([f32; 4], [f32; 4])>,
}

pub(super) struct FlightCoverCtx {
    pub(super) k: f32,
    pub(super) c: [f32; 2],
    pub(super) r: [f32; 4],
    pub(super) rect_pt: [f32; 4],
    pub(super) px: f32,
    pub(super) py: f32,
    pub(super) pinh_dy: f32,
    pub(super) pinh_clip0: [f32; 4],
    pub(super) pcold_fade: [f32; 4],
    pub(super) pcold_fade_origin: [f32; 4],
}

pub(super) struct FlightCoverState<'a> {
    pub(super) clip: &'a mut [f32; 4],
    pub(super) hit_clip: &'a mut [f32; 4],
    pub(super) dx: &'a mut f32,
    pub(super) dy: &'a mut f32,
    pub(super) scale: &'a mut f32,
    pub(super) anchor: &'a mut [f32; 2],
    pub(super) anchor_to: &'a mut [f32; 2],
    pub(super) cover_offset: &'a mut [f32; 2],
    pub(super) outer: &'a mut Option<[[f32; 4]; 3]>,
}

pub(super) struct IsolatedInhColdCtx<'a> {
    pub(super) pcold_ref: &'a InhCold,
    pub(super) parent_cold: u32,
    pub(super) base_clip_id: u16,
    pub(super) paint_contain: Option<[f32; 2]>,
    pub(super) full_clip: [f32; 4],
    pub(super) clip: [f32; 4],
    pub(super) kids_fade: f32,
    pub(super) hit_fade: [f32; 4],
    pub(super) hit_origin: [f32; 4],
    pub(super) fade: [f32; 4],
    pub(super) fade_origin: [f32; 4],
    pub(super) rounded: Option<([f32; 4], [f32; 4])>,
    pub(super) outer: Option<[[f32; 4]; 3]>,
    pub(super) anchor: [f32; 2],
    pub(super) anchor_to: [f32; 2],
    pub(super) blur: f32,
    pub(super) eff_brightness: f32,
    pub(super) eff_color_matrix: Option<crate::color_matrix::ColorMatrix>,
    pub(super) smart_invert_exempt: bool,
    pub(super) eff_font_smoothing: Option<crate::text::FontSmoothing>,
    pub(super) cover_offset: [f32; 2],
    pub(super) pressed: f32,
    pub(super) press_to: Option<crate::color::Color>,
    pub(super) screen_units: crate::el::ScreenScale,
}

#[cold]
#[inline(never)]
pub(super) fn skip_hidden_isolated_node_cold(
    core: &mut RuntimeCore, pass: &PaintPass, subtree_key: Option<&str>,
    (i, pos, has_children): (usize, usize, bool), mut pinh: Inh,
) -> Result<usize, String> {
    if let Some(key) = subtree_key {
        return Err(invalid(format_args!("element {key:?} is hidden")));
    }
    if pass.write_drawn {
        core.paint.drawn[i] = [0.0; 4];
    }
    if pass.can_cull_subtrees {
        return Ok(subtree_end_fast(&core.tree, &core.paint.keep.or_init().recs, i));
    }
    if has_children {
        pinh.set_anchor_hidden(true);
        core.paint.inh_scratch[i] = pinh;
    }
    Ok(pos + 1)
}

#[cold]
#[inline(never)]
pub(super) fn apply_isolated_sticky_fade_and_reveal_cold(
    core: &mut RuntimeCore, i: usize, parent_cold: u32, pinh: &mut Inh, pcold_buf: &mut Option<InhCold>,
) {
    let parent = core.tree.node(i).parent();
    if parent_cold != 0 {
        let first_fade = core.paint.inh_cold_of(pinh).first_fade;
        if first_fade < 1.0 {
            if parent.is_some_and(|pr| is_first_child(&core.tree, pr, i)) {
                pinh.opacity *= first_fade;
                core.paint.update_inh_mod(pinh, |m| m.paint_opacity *= first_fade);
            }
            let mut c = *core.paint.inh_cold_of(pinh);
            c.first_fade = 1.0;
            *pcold_buf = Some(c);
        }
    }
    if let Some(span) = core.tree.node(i).sticky.as_ref().and_then(|st| st.reveal)
        && let Some(pr) = parent
    {
        let held = if core.tree.has_sticky {
            core.scroll.stuck.get(pr).map_or(0.0, |&st| sticky::max_stuck(st))
        } else {
            0.0
        };
        let shown = (held / span).clamp(0.0, 1.0);
        pinh.opacity *= shown;
        core.paint.update_inh_mod(pinh, |m| m.paint_opacity *= shown);
    }
}

#[inline]
fn hide_isolated_anchor(paint: &mut paint_state::PaintState, i: usize, has_children: bool, pinh: &mut Inh) -> bool {
    if has_children {
        pinh.set_anchor_hidden(true);
        pinh.opacity = 0.0;
        paint.update_inh_mod(pinh, |m| { m.paint_opacity = 0.0; m.hit_opacity = 0.0; });
        paint.inh_scratch[i] = *pinh;
    }
    false
}

#[inline]
fn apply_exiting_anchor(
    core: &mut RuntimeCore,
    (i, node_id, mode): (usize, NodeId, IsolatedScaleMode),
    p: &rune_motion::Presented,
    pinh: &mut Inh,
    pcold_buf: &mut Option<InhCold>,
) -> bool {
    if !core.subtree_exiting(i) {
        return false;
    }
    let Some((mut target, mut k, mut bounds)) = core.paint.last_anchor_targets.get(&node_id).copied() else {
        return false;
    };
    let Some(a) = core.tree.node(i).above.as_ref() else {
        return false;
    };
    if let Some(r) = mode.ratio() {
        (target, k, bounds) = (target.map(|v| v * r), k * r, bounds.map(|v| v * r));
    }
    let mut pc = pcold_buf.unwrap_or_else(|| *core.paint.inh_cold_of(pinh));
    core.anchored_inh_at(i, a, target, k, bounds, ScaleMotion::Still, p, pinh, &mut pc);
    core.paint.update_inh_mod(pinh, |m| m.scale = k);
    *pcold_buf = Some(pc);
    true
}

/// Applies anchored-overlay positioning to `pinh` and `pcold_buf`, returning `false` when an
/// unresolved anchor suppresses the node.
#[cold]
#[inline(never)]
pub(super) fn apply_isolated_anchored_overlay_cold(
    core: &mut RuntimeCore,
    (i, node_id, mode, has_children): (usize, NodeId, IsolatedScaleMode, bool),
    p: &rune_motion::Presented,
    pinh: &mut Inh,
    pcold_buf: &mut Option<InhCold>,
) -> bool {
    let Some(a) = core.tree.node(i).above.as_ref() else { return true };
    if a.rect.is_some() {
        let Some(raw_target) = a.explicit_target() else {
            return apply_exiting_anchor(core, (i, node_id, mode), p, pinh, pcold_buf)
                || hide_isolated_anchor(&mut core.paint, i, has_children, pinh);
        };
        let mut pc = pcold_buf.unwrap_or_else(|| *core.paint.inh_cold_of(pinh));
        let resolved_scale = if let Some(ratio) = mode.ratio() {
            core.anchored_inh_rect_scaled(i, a, raw_target, p, ratio, pinh, &mut pc)
        } else {
            let saved = core.anchored_inh_rect(i, a, raw_target, p, pinh, &mut pc);
            core.paint.last_anchor_targets.insert(node_id, saved);
            Some(saved.1)
        };
        let Some(new_scale) = resolved_scale else {
            return hide_isolated_anchor(&mut core.paint, i, has_children, pinh);
        };
        core.paint.update_inh_mod(pinh, |m| m.scale = new_scale);
        *pcold_buf = Some(pc);
        return true;
    }
    let Some(j) = crate::runtime::anchor::anchor_index_live_in_tree(
        &core.tree, core.key_index(),
        i, a, |idx| core.subtree_exiting(idx),
    ) else {
        return apply_exiting_anchor(core, (i, node_id, mode), p, pinh, pcold_buf)
            || hide_isolated_anchor(&mut core.paint, i, has_children, pinh);
    };
    let mut pc = pcold_buf.unwrap_or_else(|| *core.paint.inh_cold_of(pinh));
    let new_scale = if let Some(ratio) = mode.ratio() {
        core.anchored_inh_scaled(i, j, a, p, ratio, pinh, &mut pc)
    } else {
        let saved = core.anchored_inh(i, j, a, p, pinh, &mut pc);
        core.paint.last_anchor_targets.insert(node_id, saved);
        saved.1
    };
    core.paint.update_inh_mod(pinh, |m| m.scale = new_scale);
    *pcold_buf = Some(pc);
    true
}

#[cold]
#[inline(never)]
pub(super) fn apply_isolated_sticky_inh_cold(
    core: &mut RuntimeCore,
    (i, node_parent, s, ratio_opt): (usize, Option<usize>, f32, Option<f32>),
    p: &rune_motion::Presented,
    pinh: &mut Inh,
    pinh_clips: &mut ([f32; 4], [f32; 4]),
    pcold_buf: &mut Option<InhCold>,
    layers: &[(usize, usize, usize)],
) -> f32 {
    let kf = core.apply_sticky_inh_at_scale(i, node_parent, p, pinh, pinh_clips, pcold_buf, layers, s, ratio_opt);
    if let Some(ratio) = ratio_opt.filter(|&r| r != 1.0)
        && let Some(band) = node_parent.and_then(|pr| crate::runtime::scroll::edge::sticky_band_for(&core.scroll.sticky_bands, pr))
    {
        if let Some(top) = band.top && core.sticky_y_of(i).is_some_and(|(e, ..)| e == crate::el::StickyEdge::Top) {
            pinh_clips.1[1] = (top * ratio).max(pinh_clips.0[1]);
        }
        if core.sticky_x_of(i).is_some() {
            if let Some(left) = band.left { pinh_clips.1[0] = (left * ratio).max(pinh_clips.0[0]); }
            if let Some(right) = band.right { pinh_clips.1[2] = (right * ratio).min(pinh_clips.0[2]); }
        }
    }
    kf
}

#[cold]
#[inline(never)]
pub(super) fn reopen_isolated_raised_layers_cold(
    core: &mut RuntimeCore, (node_parent, subtree_root, s): (Option<usize>, Option<usize>, f32),
    pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>, layers: &mut Vec<(usize, usize, usize)>,
) {
    let mut pc = pcold_buf.unwrap_or_else(|| *core.paint.inh_cold_of(pinh));
    core.reopen_raised_layers(node_parent, subtree_root, pinh, pinh_clips, &mut pc, layers, s);
    *pcold_buf = Some(pc);
}

#[cold]
#[inline(never)]
pub(super) fn apply_isolated_flight_inh_cold(
    core: &mut RuntimeCore, ctx: FlightInhCtx, pinh: &mut Inh,
    pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>,
) -> Option<pose::FlightDest> {
    let mut pc = pcold_buf.unwrap_or_else(|| *core.paint.inh_cold_of(pinh));
    let (root_dy, target_y) = (
        core.root_y_offset(),
        core.commit.flight_target_y_tree(&core.tree, core.tree.geom(&core.commit.layout), ctx.i),
    );
    let dest = core.motion.flight_inh_tree(
        &core.tree, &mut core.paint, &core.scene, core.commit.commit_gen(), &core.scroll,
        ctx.node_id, ctx.node_parent, ctx.lifted, ctx.presented_y, target_y, root_dy, ctx.s,
        ctx.target_scale, core.viewport, false, pinh, pinh_clips, &mut pc,
    );
    *pcold_buf = Some(pc);
    dest
}

#[inline(never)]
pub(super) fn certify_offscreen_subtree_cull(
    core: &RuntimeCore,
    pass: &PaintPass,
    ctx: OffscreenCullCtx,
) -> Option<usize> {
    let tree = &core.tree;
    let has_focus = core.kbd.focus.path().is_some();
    let n_target = core.node_target(ctx.i);
    for j in (ctx.i + 1)..ctx.end {
        let d = tree.node(j);
        if (!pass.all_resting && !core.scene_is_resting(d.id)) || d.sticky.is_some() {
            return None;
        }
        if let Some(vc) = d.vis.cold.get() {
            if vc.rotate != 0.0 || vc.rotate_x != 0.0 || vc.rotate_y != 0.0
                || vc.affine.is_some() || vc.transform_3d.is_some()
            {
                return None;
            }
            if !ctx.empty_clip
                && (vc.blur > 0.0 || vc.motion_blur.is_some() || vc.render_effect.is_some() || vc.effect.is_some() || vc.outline.is_some())
            {
                return None;
            }
        }
        if ctx.empty_clip {
            continue;
        }
        if d.static_scale != 1.0
            || d.scale_track()
            || d.looping.is_some()
            || d.vis.uniform_scale_xy() != 1.0
            || d.vis.screen_box()
            || ctx.screen_units.screen_text
            || d.vis.cold.get().is_some_and(|vc| vc.screen_units != crate::el::ScreenUnitOverride::INHERIT)
            || d.has_press_scale() || d.handlers.get().is_some_and(|h| ctx.unclipped_cull && h.press_offset.is_some())
            || d.cold.get().is_some_and(|c| !c.live.is_empty() || (ctx.unclipped_cull && c.rare.get().is_some_and(|r| r.retired_size_frac != 0)))
            || core.motion.has_retreating_shadows(d.id)
            || pass.default_ring == Some(j)
            || (has_focus && core.node_focus_ring(j, pass.default_ring).is_some())
        {
            return None;
        }
        let text_bleed = match d.text_spec() {
            Some(sp) => {
                if ctx.unclipped_cull && !sp.cold.line_layouts.is_empty() {
                    return None;
                }
                sp.paint_bleed_pt() * ctx.scale_px
            }
            None => 0.0,
        };
        let shadow_bleed = if d.vis.shadows.is_empty() {
            0.0
        } else {
            core.shadow_bleed_px(d.id, &d.vis.shadows, 1.5, false, ctx.scale_px)
        };
        if ctx.clipped_cull {
            if ctx.base_bleed + shadow_bleed + text_bleed + 2.0 >= ctx.clip_gap {
                return None;
            }
        } else if !d.in_flow()
            || d.scroll.is_some()
            || d.scroll_axes.x()
            || d.vis.offset != [0.0; 2]
            || { let dt = core.node_target(j); !(dt[0] >= n_target[0] && dt[1] >= n_target[1] && dt[2] <= n_target[2] && dt[3] <= n_target[3]) }
            || ctx.base_bleed + shadow_bleed + text_bleed + 4.0 >= ctx.screen_gap
        {
            return None;
        }
    }
    Some(ctx.end)
}

#[cold]
#[inline(never)]
pub(super) fn isolated_motion_blur_margin_cold(n: &Node, sc: f32, s: f32) -> f32 {
    let base = n.vis.cold.get().and_then(|c| c.motion_blur.as_deref()).map_or(0.0, |m| m.max_radius());
    let live_cap = if base == 0.0
        && n.cold.get().is_some_and(|c| {
            c.live.iter().any(|b| {
                matches!(b.property, crate::live::Property::MotionBlur | crate::live::Property::MotionBlurAffine)
            })
        })
    {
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
pub(super) fn resolve_and_open_isolated_turn_cold(
    core: &mut RuntimeCore,
    pass: &mut PaintPass,
    target: &mut CaptureTarget,
    ctx: IsolatedTurnCtx<'_>,
    clips: TurnClips<'_>,
) -> Result<IsolatedTurnOut, String> {
    let TurnClips { pinh_clip0, clip, fade, fade_origin, rounded } = clips;
    let s = pass.scale;
    let (own_rotate_x, own_rotate_y, can_snap, origin, hairline) = {
        let n = core.tree.node(ctx.i);
        let (rx, ry) = (presented_rotate_x(&core.scene, n), presented_rotate_y(&core.scene, n));
        let can_snap = !ctx.snap_disabled && ctx.rotate == 0.0 && rx == 0.0 && ry == 0.0
            && !n.vis.has_transform_3d() && !n.vis.has_layer_affine() && ctx.press_xy.is_none();
        (rx, ry, can_snap, n.vis.origin, n.vis.cold.get().is_some_and(|c| c.hairline))
    };
    let mut r = if can_snap && ctx.snap_aligned { ctx.r_exact.map(f32::round) } else { ctx.r_exact };
    let hairline_alpha = if hairline {
        let (hr, a) = pixel_snap::hairline(r, ctx.r_exact);
        r = hr;
        a
    } else {
        1.0
    };
    let (w, h) = ((r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0));
    let turn_pivot = pose::turn_pivot(ctx.flight_dest, origin, ctx.rect_pt, ctx.centre_to, s);
    let size_px = [((ctx.rect_pt[2] - ctx.rect_pt[0]) * s).max(0.0), ((ctx.rect_pt[3] - ctx.rect_pt[1]) * s).max(0.0)];
    let own_turn = resolve_own_turn(
        ctx.rotate, own_rotate_x, own_rotate_y, &core.tree.node(ctx.i).vis, ctx.press_xy, turn_pivot, size_px, ctx.sc * s,
    );
    let (node_turn, turn_index) = if ctx.parent_turn == 0 && own_turn.is_none() {
        (None, 0)
    } else {
        let mut outer_clip = intersect(*pinh_clip0, *clip);
        if let Some((mask, _)) = *rounded {
            outer_clip = intersect(outer_clip, mask);
        }
        compose_turn(&mut core.paint.turn_scratch, ctx.parent_turn, own_turn, ([r[0], r[1], w, h], outer_clip))
    };
    let mut screen_r = [r[0], r[1], r[2].max(r[0]), r[3].max(r[1])];
    if let Some(t) = node_turn {
        screen_r = t.bbox(screen_r);
    }
    if let Some(key) = ctx.subtree_key {
        target.fit_subtree(pass.mode, key, screen_r, ctx.sc * s)?;
    }
    let mut turned_layer_idx = None;
    if let Some(lt) = own_turn {
        if !node_turn.is_some_and(Turn::is_singular) {
            if ctx.is_flight {
                let fs = core.fade_stops();
                let node_id = core.tree.node(ctx.i).id;
                layers::maybe_isolate_flight_fade_stops(
                    ctx.i, node_id, true, false, false, core.motion.flight_clips(), fs,
                    [r[0], r[1], w, h], (&mut *clip, &mut *fade, &mut *fade_origin),
                    &mut core.instances, &mut pass.layers, core.surfaces.len(),
                );
            }
            turned_layer_idx = Some(open_turned_layer(
                &mut core.instances, &mut pass.layers, (ctx.i, core.surfaces.len()),
                [r[0], r[1], w, h], lt, (clip, fade, fade_origin, rounded),
            ));
        } else {
            (*clip, *fade, *fade_origin, *rounded) = (NO_CLIP, [0.0; 4], NO_CLIP, None);
        }
        *pinh_clip0 = NO_CLIP;
    }
    Ok(IsolatedTurnOut { can_snap, r, hairline_alpha, w, h, screen_r, own_turn, node_turn, turn_index, turned_layer_idx })
}

#[cold]
#[inline(never)]
pub(super) fn record_isolated_unturned_drawn_cold(
    unturned_drawn: &mut Vec<([f32; 4], [f32; 4])>, n_nodes: usize, i: usize, r: [f32; 4], s: f32, full_clip: [f32; 4],
) {
    if unturned_drawn.is_empty() {
        unturned_drawn.resize(n_nodes, ([0.0; 4], NO_CLIP));
    }
    unturned_drawn[i] = (r.map(|v| v / s), full_clip);
}

#[cold]
#[inline(never)]
pub(super) fn apply_isolated_mask_cold(
    core: &RuntimeCore, i: usize, p: &rune_motion::Presented, r: [f32; 4], k: f32,
    clips: (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4]),
) -> Option<layers::MixedMaskFade> {
    let mut unused_growth = None;
    core.apply_node_mask_and_row_fade(i, p, r, k, -1.0, &mut unused_growth, clips)
}

#[cold]
#[inline(never)]
pub(super) fn isolated_outline_margin_cold(
    ol: crate::el::Outline,
    mode: IsolatedScaleMode,
    (s, sc, non_scaling_strokes): (f32, f32, bool),
    (slant, w, h): (f32, f32, f32),
) -> f32 {
    let scale_ratio = mode.ratio().unwrap_or(1.0);
    let target_s = s * scale_ratio;
    let stroke_user_sc = if non_scaling_strokes && sc > 1e-6 * scale_ratio {
        1.0
    } else if scale_ratio == 1.0 {
        sc
    } else {
        sc / scale_ratio
    };
    let ow = pixel_snap::line_width(ol.width * target_s) * stroke_user_sc;
    let g = (pixel_snap::line_width(ol.offset * target_s) * stroke_user_sc + ow).max(0.0);
    let max_t = if slant != 0.0 && slant.is_finite() && w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite() {
        w / h
    } else {
        0.0
    };
    if max_t.is_finite() && max_t > 0.0 {
        let t = slant.clamp(-max_t, max_t);
        (g * ((1.0 + t * t).sqrt() + t.abs())).max(g)
    } else {
        g
    }
}

#[cold]
#[inline(never)]
pub(super) fn isolated_input_caret_cold(core: &mut RuntimeCore, i: usize, r: [f32; 4], sc: f32, s: f32) -> Option<[f32; 4]> {
    let redacted = core.tree.node_is_secure(i);
    let n = core.tree.node(i);
    n.input
        .as_ref()
        .filter(|inp| inp.edit.focused && core.can_focus(i) && !core.node_disabled(i))
        .and_then(|_| {
            input_caret(
                n, core.tree.geom(&core.commit.layout).inset(n), r, sc, s, false, redacted, &core.text, &mut core.edit,
            )
            .map(|(c, _)| c)
        })
}

#[cold]
#[inline(never)]
pub(super) fn resolve_and_apply_isolated_color_filters_cold(
    core: &mut RuntimeCore, i: usize, first_instance: usize, pcold_ref: &InhCold,
) -> (f32, bool, Option<crate::color_matrix::ColorMatrix>) {
    let (eff_brightness, smart_invert_exempt, eff_color_matrix) = core.node_eff_color_filters(i, pcold_ref);
    if (eff_brightness - 1.0).abs() > 1e-6 {
        blend::apply_instances_brightness(&mut core.instances[first_instance..], eff_brightness, core.paint.srgb_blend);
    }
    if let Some(matrix) = eff_color_matrix {
        blend::apply_instances_color_matrix(&mut core.instances[first_instance..], matrix, core.paint.srgb_blend);
    }
    (eff_brightness, smart_invert_exempt, eff_color_matrix)
}

#[cold]
#[inline(never)]
pub(super) fn apply_isolated_pack_fade_cold(instances: &mut [Instance], fade: [f32; 4], fade_origin: [f32; 4], clip: [f32; 4]) {
    let packed_fade = crate::render::pack_fade(fade, fade_origin, clip);
    for instance in instances {
        instance.fade = if instance.clip == clip {
            packed_fade
        } else {
            crate::render::pack_fade(fade, fade_origin, instance.clip)
        };
    }
}

#[cold]
#[inline(never)]
pub(super) fn clip_isolated_text_instances_cold(
    core: &mut RuntimeCore, (i, ts): (usize, usize), rects: ([f32; 4], [f32; 4]), sc: f32,
    clip: [f32; 4], fade: [f32; 4], fade_origin: [f32; 4],
) {
    let text_clip = if core.tree.node(i).collapsing() && !core.tree.node(i).clips_both_axes() {
        intersect(clip, rects.0)
    } else {
        clip
    };
    core.clip_text_instances(i, Some(ts), rects, sc, text_clip, fade, fade_origin);
}

#[cold]
#[inline(never)]
pub(super) fn apply_isolated_child_clip_fade_cold(
    core: &mut RuntimeCore,
    pass: &mut PaintPass,
    ctx: ChildClipFadeCtx,
    clips: (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4]),
) {
    let n = core.tree.node(ctx.i);
    let (axes, fade_axes) = (n.child_clip_axes(), n.clip_axes().unwrap_or(crate::el::ClipAxes::Both));
    let s = pass.scale;
    let rs = if pass.mode.is_live() {
        core.paint.slide_anchor(
            &core.tree, core.tree.geom(&core.commit.layout), &core.motion, &core.scene,
            s, core.reduced_motion, ctx.i, ctx.rect_pt, ctx.r_exact, ctx.r,
            if ctx.unscaled { 1.0 } else { ctx.sc },
        )
    } else {
        ctx.r
    };
    let allow_sfb = ctx.allow_layer && !ctx.in_cache;
    core.apply_child_clip_fade(
        ctx.i, [ctx.r[0], ctx.r[1], ctx.w, ctx.h], axes, fade_axes.mask_fade(ctx.f), rs, ctx.sc * s,
        ctx.bottom, false, ctx.allow_layer, allow_sfb, ctx.rounded, clips, &mut pass.layers,
    );
}

#[cold]
#[inline(never)]
pub(super) fn apply_isolated_row_mask_cold(
    core: &mut RuntimeCore,
    layers: &mut Vec<(usize, usize, usize)>,
    (i, r_in, w, h): (usize, [f32; 4], f32, f32),
    (sc, s, allow_layer): (f32, f32, bool),
    (hit_clip, clip, fade, fade_origin): (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4], &mut [f32; 4]),
) {
    hit_clip[3] = hit_clip[3].min(r_in[3]);
    let mut r = r_in;
    if let Some(g) = core.motion.grows.get(&core.tree.node(i).id) { r[3] += g.text_lead() * sc * s; }
    let mut next_clip = *clip;
    next_clip[3] = next_clip[3].min(r[3]);
    if let Some(top) = core.paint.row_lifts.iter().any(|&(ri, _)| ri == i).then(|| core.fold_lift_clip_top_px(i, r, sc * s)) {
        next_clip[1] = next_clip[1].max(top);
    }
    let fea = [0.0, 0.0, 0.0, core.growth_feather(i)];
    let isolated = core.maybe_isolate_mixed_fade_layer(
        i, [r[0], r[1], w, h], allow_layer, next_clip, r, fea,
        (&mut *clip, &mut *fade, &mut *fade_origin), layers,
    );
    *clip = next_clip;
    if (isolated & (1u8 << 3)) != 0 { clip[3] = r[3]; }
    inherit_fade(fade, fade_origin, *clip, r, fea);
}

#[cold]
#[inline(never)]
pub(super) fn rebase_isolated_flight_cover_cold(ctx: FlightCoverCtx, st: FlightCoverState<'_>) {
    *st.clip = intersect(*st.clip, ctx.r);
    *st.hit_clip = intersect(*st.hit_clip, ctx.r);
    let plain = [*st.dx, *st.dy];
    *st.dx = ctx.rect_pt[0] - ctx.px + ctx.c[0] / ctx.k;
    *st.dy += ctx.rect_pt[1] - ctx.py - ctx.pinh_dy + ctx.c[1] / ctx.k;
    (*st.scale, *st.anchor, *st.anchor_to) = (ctx.k, [ctx.rect_pt[0], ctx.rect_pt[1]], [ctx.rect_pt[0], ctx.rect_pt[1]]);
    *st.cover_offset = [*st.dx - plain[0], *st.dy - plain[1]];
    *st.outer = Some([ctx.pinh_clip0, ctx.pcold_fade, ctx.pcold_fade_origin]);
}

#[cold]
#[inline(never)]
pub(super) fn store_non_default_isolated_inh_cold(
    paint: &mut paint_state::PaintState, next_rigid: &mut [f32; 2], ctx: IsolatedInhColdCtx<'_>,
) -> (u16, u32) {
    let mut next_cold = *ctx.pcold_ref;
    if let Some(o) = ctx.paint_contain {
        next_cold.contain_at(next_rigid, o);
    }
    (next_cold.first_fade, next_cold.fade, next_cold.fade_origin, next_cold.paint_fade, next_cold.paint_fade_origin) =
        (ctx.kids_fade, ctx.hit_fade, ctx.hit_origin, ctx.fade, ctx.fade_origin);
    (next_cold.rounded, next_cold.outer, next_cold.anchor, next_cold.anchor_to, next_cold.blur, next_cold.brightness, next_cold.color_matrix, next_cold.smart_invert_exempt) =
        (ctx.rounded, ctx.outer, ctx.anchor, ctx.anchor_to, ctx.blur, ctx.eff_brightness, ctx.eff_color_matrix, ctx.smart_invert_exempt);
    next_cold.font_smoothing = ctx.eff_font_smoothing;
    (next_cold.cover, next_cold.pressed, next_cold.press_to, next_cold.snap_parent, next_cold.screen_units) =
        (ctx.cover_offset, ctx.pressed, ctx.press_to, None, ctx.screen_units);
    let clip_id = paint.store_inh_clips(ctx.base_clip_id, ctx.full_clip, ctx.clip, &mut next_cold);
    let cold_idx = paint.store_inh_cold(ctx.parent_cold, next_cold);
    (clip_id, cold_idx)
}
