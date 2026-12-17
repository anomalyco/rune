//! Semantic layer, clip, transform, and opacity-group stack management for
//! [`Runtime::frame_snapshot`].

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;
use super::super::*;
use crate::runtime::paint::build::layers::{LayerScope, NodeLayers};

impl PaintStateBuildSnapshotLayersExt for paint_state::PaintState {
    #[cold]
    #[inline(never)]
    #[allow(clippy::type_complexity)]
    fn snapshot_open_turned_layer(
        &mut self,
        i: usize,
        key: Option<&str>,
        turn: crate::render::LayerTransform,
        (clip, fade, fade_origin, rounded): (
            &mut [f32; 4],
            &mut [f32; 4],
            &mut [f32; 4],
            &mut Option<([f32; 4], [f32; 4])>,
        ),
        s: f32,
    ) {
        let inv_s = inv_scale(s);
        let mat = match turn {
            crate::render::LayerTransform::Rotate { angle, pivot } => turn_matrix_pt(angle, pivot, inv_s),
            crate::render::LayerTransform::Affine([a, b, c, d, tx, ty]) => [a, b, c, d, tx * inv_s, ty * inv_s],
            crate::render::LayerTransform::Perspective(h) => {
                if let Some(rec) = self.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
                    rec.warn("perspective_transform", key);
                }
                let [a, b, c, d, tx, ty] = crate::render::perspective_approx_affine(h);
                [a, b, c, d, tx * inv_s, ty * inv_s]
            }
        };
        if let Some(rec) = self.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
            if fade.iter().any(|&f| f != 0.0) {
                rec.warn("soft_clip", key);
            }
            let cmd = PaintCommand::PushTransform(mat);
            rec.record_ancestor_op(i, cmd.clone());
            rec.push(cmd);
            rec.push_scope(i, 1);
        }
        (*clip, *fade, *fade_origin, *rounded) = (NO_CLIP, [0.0; 4], NO_CLIP, None);
    }

    /// Pushes a children-only clip introduced in `finish_node_paint` (e.g. padding-box inset
    /// for a bordered `clip_rounded`/`clip_corners`, `El::scroll`, `El::clip`, collapsing
    /// container, fold lift, or flight cover), plus a `"soft_clip"` diagnostic when scroll/clip
    /// edge fades are non-zero.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn snapshot_push_child_clip(
        &mut self,
        i: usize,
        key: Option<&str>,
        prev_clip: [f32; 4],
        next_clip: [f32; 4],
        child_round: Option<([f32; 4], [f32; 4])>,
        own_fade: [f32; 4],
        skip_paint: bool,
        effective_opacity: f32,
        s: f32,
    ) {
        let inv_s = inv_scale(s);
        let Some(rec) = self.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) else { return };
        if own_fade.iter().any(|&f| f != 0.0) && effective_opacity > 0.001 && !skip_paint {
            rec.warn("soft_clip", key);
        }
        if skip_paint || effective_opacity <= 0.001 {
            return;
        }
        let mut pushed: u8 = 0;
        let mut after_round = prev_clip;
        if let Some((mr, cr)) = child_round {
            let cmd = PaintCommand::PushClip(rounded_box_pt(
                [mr[0], mr[1], (mr[2] - mr[0]).max(0.0), (mr[3] - mr[1]).max(0.0)],
                cr,
                inv_s,
            ));
            rec.record_ancestor_op(i, cmd.clone());
            rec.push(cmd);
            pushed = pushed.saturating_add(1);
            after_round = intersect(prev_clip, mr);
        }
        // Skip pushing a duplicate rectangular clip identical to the node's own `clip_rounded`.
        if next_clip != after_round && is_finite_clip(next_clip) && rec.node_round_mask != Some((i, next_clip)) {
            let cmd = PaintCommand::PushClip(RoundedBox {
                rect: clip_edges_to_xywh_pt(next_clip, rec.node_open_bounds_px, inv_s),
                radii: [0.0; 4],
            });
            rec.record_ancestor_op(i, cmd.clone());
            rec.push(cmd);
            pushed = pushed.saturating_add(1);
        }
        if pushed > 0 {
            rec.push_scope(i, pushed);
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateBuildSnapshotLayersExt {
    fn snapshot_open_turned_layer(&mut self, i: usize, key: Option<&str>, turn: crate::render::LayerTransform, outer: (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4], &mut Option<([f32; 4], [f32; 4])>), s: f32);
    fn snapshot_push_child_clip(&mut self, i: usize, key: Option<&str>, prev_clip: [f32; 4], next_clip: [f32; 4], child_round: Option<([f32; 4], [f32; 4])>, own_fade: [f32; 4], skip_paint: bool, effective_opacity: f32, s: f32);
}

impl PaintBuildSnapshotLayersCoreExt for RuntimeCore {

    #[cold]
    #[inline(never)]
    fn snapshot_reopen_raised_layers(
        &mut self,
        node_parent: Option<usize>,
        stop_at: Option<usize>,
        pinh: &mut Inh,
        pinh_clips: &mut ([f32; 4], [f32; 4]),
        pcold: &mut InhCold,
    ) {
        // Out of its ancestors' layers: their opacity applies directly instead.
        let pinh_op = pinh.opacity;
        self.paint.update_inh_mod(pinh, |m| m.paint_opacity = pinh_op);
        pinh_clips.1 = pinh_clips.0;
        pcold.paint_fade = pcold.fade;
        pcold.paint_fade_origin = pcold.fade_origin;
        pinh.set_in_cache(false);
        pinh.set_skip_paint(false);
        pcold.rounded = None;

        let keep_rect_clips = is_finite_clip(pinh_clips.0);
        let mut chain = std::mem::take(&mut self.paint.order_above);
        chain.clear();
        let mut parent = node_parent;
        while let Some(p) = parent {
            chain.push(p as u32);
            if stop_at == Some(p) {
                break;
            }
            parent = self.tree.nodes[p].parent();
        }
        if let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
            for &p_u32 in chain.iter().rev() {
                let p = p_u32 as usize;
                let Some(&(start, end)) = rec.node_op_ranges.get(p) else { continue };
                let mut pushed: u8 = 0;
                for idx in start as usize..end as usize {
                    let cmd = rec.ancestor_ops[idx].clone();
                    let replay = match &cmd {
                        PaintCommand::PushTransform(_) => true,
                        PaintCommand::PushClip(rb) => {
                            keep_rect_clips || rb.radii.iter().any(|&r| r > 0.0)
                        }
                        _ => false,
                    };
                    if replay {
                        rec.push(cmd);
                        pushed = pushed.saturating_add(1);
                    }
                }
                if pushed > 0 {
                    rec.push_scope(p, pushed);
                }
            }
        }
        chain.clear();
        self.paint.order_above = chain;
    }

    #[cold]
    #[inline(never)]
    fn snapshot_close_layers(
        &mut self,
        to_parent: Option<Option<usize>>,
    ) {
        let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) else { return };
        match to_parent {
            None => {
                while let Some(scope) = rec.scopes.pop() {
                    rec.pop_scope(scope);
                }
            }
            Some(node_parent) => {
                let nodes = &self.tree.nodes;
                while let Some(&scope) = rec.scopes.last() {
                    let mut parent = node_parent;
                    while parent.is_some_and(|p| p != scope.ancestor) {
                        parent = nodes[parent.unwrap()].parent();
                    }
                    if parent == Some(scope.ancestor) {
                        break;
                    }
                    rec.scopes.pop();
                    rec.pop_scope(scope);
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn snapshot_open_node_layers(
        &mut self,
        node: NodeLayers<'_>,
    ) -> LayerScope {
        let NodeLayers {
            i, s, p, pinh, pinh_clips, pcold_buf, r, radii, w, h, sc,
            effective_opacity, paint_own, visible, dissolve, node_turn,
            clip, fade, fade_origin, rounded, isolate,
            ..
        } = node;
        let inv_s = inv_scale(s);
        let skip_paint = pinh.skip_paint();
        let n = &self.tree.nodes[i];
        let snap_disabled = pinh.snap_off() || n.vis_flags.no_pixel_snap();
        let continuous = n.vis_flags.continuous_corners();
        let own_shader = n.vis.cold.get().and_then(|vc| vc.shader.as_ref()).cloned();
        let mask_r = self.clamp_to_scroll_viewport(i, r, snap_disabled, s);
        let (mw, mh) = ((mask_r[2] - mask_r[0]).max(0.0), (mask_r[3] - mask_r[1]).max(0.0));
        let n = &self.tree.nodes[i];
        let own_round = n
            .vis
            .clip_corners
            .or_else(|| {
                n.vis.clip_radius.map(|radius| {
                    if n.vis.radii() != [0.0; 4] { p.radius.0 } else { [radius; 4] }
                })
            })
            .map(|cr| {
                let half = mw.min(mh) * 0.5;
                let cr = cr.map(|rad| {
                    let v = (rad.max(0.0) * sc * s).min(half);
                    if continuous && v > 0.0 { -v } else { v }
                });
                (mask_r, cr)
            });

        let mut hit_clip = intersect(pinh_clips.0, *clip);
        if let Some((rect, _)) = own_round {
            hit_clip = intersect(hit_clip, rect);
        }
        let (mut hit_fade, mut hit_origin) = { let pc = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh)); (pc.fade, pc.fade_origin) };
        inherit_fade(&mut hit_fade, &mut hit_origin, hit_clip, *fade_origin, *fade);

        let pinh_paint_opacity = self.paint.inh_mod_of(pinh).paint_opacity;
        let paint_visible_alpha = (paint_own * pinh_paint_opacity) > 0.001;
        let shader_isolate =
            own_shader.is_some() && effective_opacity > 0.001 && w > 0.0 && h > 0.0;
        if let Some(shader) = own_shader.as_ref()
            && shader_isolate
            && shader.uses_clock()
            && visible
        {
            self.paint.shader_clocks_active = true;
        }

        let key = n.key.as_deref();
        let has_row_mask = self.paint.row_mask_at(i) >= 0.0;
        let has_mask_clip = (!p.mask.is_none() || has_row_mask)
            && *clip != pinh_clips.1
            && is_finite_clip(*clip);
        let has_soft_clip = (!p.mask.is_none() && p.mask.feather.0.iter().any(|&f| f != 0.0))
            || (has_row_mask && self.growth_feather(i) != 0.0);
        let backdrop_blur = n.vis.backdrop_blur > 0.0
            && !self.host.system_reduced_transparency
            && !skip_paint
            && visible
            && effective_opacity > 0.001
            && paint_own * pinh_paint_opacity * n.vis.paint_alpha > 0.001;
        let backdrop_effect = n.vis.effect.is_some_and(|e| e.backdrop && e.applies_opacity)
            && !skip_paint
            && visible
            && effective_opacity > 0.001;
        let has_cutouts = !skip_paint && paint_visible_alpha && !n.vis.cutouts.is_empty();
        let has_linear_mask = !skip_paint && paint_visible_alpha && w > 0.0 && h > 0.0
            && n.vis.cold.get().is_some_and(|vc| vc.mask.is_some());
        let has_blend_mode = !n.vis.blend_mode().is_normal() && visible && effective_opacity > 0.001;
        let has_motion_blur = !skip_paint && paint_visible_alpha && w > 0.0 && h > 0.0 && !self.reduced_motion
            && (n.vis.cold.get().is_some_and(|vc| vc.motion_blur.is_some())
                || n.cold.get().is_some_and(|c| c.live.iter().any(|b| matches!(b.property, crate::live::Property::MotionBlur | crate::live::Property::MotionBlurAffine))));
        let has_continuous = continuous
            && (radii.iter().any(|&v| v > 0.0)
                || own_round.is_some_and(|(_, cr)| cr.iter().any(|&v| v != 0.0)))
            && visible
            && effective_opacity > 0.001;

        let mut pushed_pops: u8 = 0;
        let mut pushed_round_mask: Option<[f32; 4]> = None;

        let open_bounds = self.snapshot_open_bounds_px(node_turn, s);
        if let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
            rec.node_round_mask = None;
            rec.node_open_bounds_px = open_bounds;
            if has_soft_clip && visible && effective_opacity > 0.001 {
                rec.warn("soft_clip", key);
            }
            if has_continuous {
                rec.warn("continuous_corners", key);
            }
            if backdrop_blur {
                rec.warn("backdrop_blur", key);
            }
            if backdrop_effect {
                rec.warn("effect", key);
            }
            if has_cutouts {
                rec.warn("cutout", key);
            }
            if has_linear_mask {
                rec.warn("mask_linear", key);
            }
            if has_motion_blur {
                rec.warn("motion_blur", key);
            }
            if p.blur > 0.0 && visible && effective_opacity > 0.001 {
                rec.warn("layer_blur", key);
            }
            if dissolve && visible && effective_opacity > 0.001 {
                rec.warn("dissolve", key);
            }
            if has_blend_mode {
                rec.warn("blend_mode", key);
            }
            if shader_isolate && visible {
                rec.warn("shader", key);
            }
            if !skip_paint && paint_visible_alpha {
                if has_mask_clip {
                    let cmd = PaintCommand::PushClip(RoundedBox {
                        rect: clip_edges_to_xywh_pt(*clip, open_bounds, inv_s),
                        radii: [0.0; 4],
                    });
                    rec.record_ancestor_op(i, cmd.clone());
                    rec.push(cmd);
                    pushed_pops = pushed_pops.saturating_add(1);
                }
                if let Some((mr, cr)) = own_round {
                    let rb = rounded_box_pt(
                        [mr[0], mr[1], (mr[2] - mr[0]).max(0.0), (mr[3] - mr[1]).max(0.0)],
                        cr,
                        inv_s,
                    );
                    let cmd = PaintCommand::PushClip(rb);
                    rec.record_ancestor_op(i, cmd.clone());
                    rec.push(cmd);
                    pushed_pops = pushed_pops.saturating_add(1);
                    pushed_round_mask = Some(mr);
                }
            }
        }

        if let Some(mask) = own_round {
            *rounded = Some(mask);
            *clip = intersect(*clip, mask.0);
        }
        if !paint_visible_alpha {
            *isolate = false;
        }
        let group_alpha = (paint_own * pinh_paint_opacity).clamp(0.0, 1.0);
        let push_opacity = !skip_paint && *isolate && group_alpha < 0.9999;
        let o = if push_opacity { 1.0 } else { group_alpha };

        if let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
            if push_opacity {
                rec.push(PaintCommand::PushOpacityGroup(group_alpha));
                pushed_pops = pushed_pops.saturating_add(1);
            }
            rec.push_scope(i, pushed_pops);
            if let Some(mr) = pushed_round_mask {
                rec.node_round_mask = Some((i, mr));
            }
            rec.node_cmd_start = rec.commands.len();
        }

        LayerScope {
            o,
            skip_paint,
            in_cache: false,
            open_cache: false,
            blur_hole: None,
            effect_emitted: backdrop_effect,
            glyphs_clear: false,
            hit_clip,
            hit_fade,
            hit_origin,
            primitive_start: 0,
            surface_start: 0,
            own_round,
            layer_round: None,
        }
    }



    /// Modulates colors of commands emitted by node `i` when `eff_brightness != 1.0`.
    #[cold]
    #[inline(never)]
    fn snapshot_apply_brightness(
        &mut self,
        i: usize,
        brightness: f32,
    ) {
        let srgb = self.paint.srgb_blend;
        let key = self.tree.nodes[i].key.as_deref();
        let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) else { return };
        let start = rec.node_cmd_start.min(rec.commands.len());
        let scale_c = |c: &mut Color| {
            if brightness <= 0.0 {
                c.r = 0.0;
                c.g = 0.0;
                c.b = 0.0;
            } else if srgb {
                c.r = crate::color::srgb_decode((srgb_encode(c.r) * brightness).clamp(0.0, 1.0));
                c.g = crate::color::srgb_decode((srgb_encode(c.g) * brightness).clamp(0.0, 1.0));
                c.b = crate::color::srgb_decode((srgb_encode(c.b) * brightness).clamp(0.0, 1.0));
            } else {
                c.r = (c.r * brightness).clamp(0.0, 1.0);
                c.g = (c.g * brightness).clamp(0.0, 1.0);
                c.b = (c.b * brightness).clamp(0.0, 1.0);
            }
        };
        let mut untinted_media = false;
        for cmd in &mut rec.commands[start..] {
            match cmd {
                PaintCommand::Fill { color, .. }
                | PaintCommand::Border { color, .. }
                | PaintCommand::Outline { color, .. }
                | PaintCommand::Caret { color, .. } => scale_c(color),
                PaintCommand::Text(run) => scale_c(&mut run.color),
                PaintCommand::Icon { tint, .. } | PaintCommand::Image { tint, .. } => {
                    if let Some(t) = tint {
                        scale_c(t);
                    } else {
                        untinted_media = true;
                    }
                }
                PaintCommand::PushTransform(_)
                | PaintCommand::PushClip(_)
                | PaintCommand::PushOpacityGroup(_)
                | PaintCommand::Pop => {}
                _ => {}
            }
        }
        if untinted_media {
            rec.warn("brightness", key);
        }
    }

    /// Applies a 5×4 sRGB colour-matrix filter to commands emitted by node `i`.
    #[cold]
    #[inline(never)]
    fn snapshot_apply_color_matrix(
        &mut self,
        i: usize,
        matrix: crate::color_matrix::ColorMatrix,
    ) {
        let key = self.tree.nodes[i].key.as_deref();
        let Some(rec) = self.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) else { return };
        let start = rec.node_cmd_start.min(rec.commands.len());
        let mut untinted_media = false;
        for cmd in &mut rec.commands[start..] {
            match cmd {
                PaintCommand::Fill { color, .. }
                | PaintCommand::Border { color, .. }
                | PaintCommand::Outline { color, .. }
                | PaintCommand::Caret { color, .. } => *color = matrix.apply(*color),
                PaintCommand::Text(run) => run.color = matrix.apply(run.color),
                PaintCommand::Icon { tint, .. } | PaintCommand::Image { tint, .. } => {
                    if let Some(t) = tint {
                        *t = matrix.apply(*t);
                    } else {
                        untinted_media = true;
                    }
                }
                PaintCommand::PushTransform(_)
                | PaintCommand::PushClip(_)
                | PaintCommand::PushOpacityGroup(_)
                | PaintCommand::Pop => {}
                _ => {}
            }
        }
        if untinted_media {
            rec.warn("color_matrix", key);
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildSnapshotLayersCoreExt {
    fn snapshot_reopen_raised_layers(&mut self, node_parent: Option<usize>, stop_at: Option<usize>, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold: &mut InhCold);
    fn snapshot_close_layers(&mut self, to_parent: Option<Option<usize>>);
    fn snapshot_open_node_layers(&mut self, node: NodeLayers<'_>) -> LayerScope;
    fn snapshot_apply_brightness(&mut self, i: usize, brightness: f32);
    fn snapshot_apply_color_matrix(&mut self, i: usize, matrix: crate::color_matrix::ColorMatrix);
}