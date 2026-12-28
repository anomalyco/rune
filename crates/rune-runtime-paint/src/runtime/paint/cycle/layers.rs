//! Isolated opacity-cycle layer opening/closing (`PaintState::end_paint_layer`,
//! `finish_cycle_layer`, `RuntimeCore::maybe_open_cycle_layer`) and un-isolated leaf cycle
//! recording (`RuntimeCore::maybe_record_leaf_cycle`) split from `cycle.rs`.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

/// Returns `Some(end)` (exclusive) for `node`'s same-band subtree only when it occupies contiguous
/// dense pre-order slots `node..end`. Reuses `PaintKeep::cur_dense_preorder` when `keep_begin`
/// populated it (`k.on`); on recording-only (`!k.on`) frames before `keep_end` runs, verifies
/// contiguity via `subtree_len_and_dense` and ensures no exiting slot sits below `end` (so
/// `CyclePaint::observe_node`'s `node >= end` check cannot miss a recycled exiting child).
#[inline]
pub(super) fn dense_subtree_end(rt: &RuntimeCore, node: usize) -> Option<usize> {
    let k = rt.paint.keep.or_init();
    if k.cur_dense_preorder {
        return Some(super::super::slide::subtree_end(&rt.tree, node));
    }
    if k.on {
        return None;
    }
    let (len, dense) = crate::runtime::paint::helpers::subtree_len_and_dense(&rt.tree, node);
    if !dense || len == 0 {
        return None;
    }
    let end = node.saturating_add(len);
    (!rt.tree.has_exiting() || rt.tree.exiting_slots().all(|s| s >= end)).then_some(end)
}

/// Whether `list` contains any slot index in `[start, end)`, using binary search only when `list`
/// is guaranteed ascending by `SlotId` (dense pre-order).
#[inline]
pub(super) fn list_has_in_range(list: &[usize], sorted: bool, start: usize, end: usize) -> bool {
    if sorted {
        sorted_has_in_range(list, start, end)
    } else {
        list.iter().any(|&i| (start..end).contains(&i))
    }
}

/// Whether `base_a` stays strictly on one side of the `0.0005` primitive alpha cull across
/// `[min_stop, max_stop]`, with a tiny `1e-6` margin for float rounding.
#[inline]
fn alpha_stable(base_a: f32, scale: f32, min_stop: f32, max_stop: f32) -> bool {
    base_a <= 0.0 || base_a * scale * min_stop > 0.0005 + 1e-6 || base_a * scale * max_stop < 0.0005 - 1e-6
}

impl CyclePaint {
    fn check_cycle_nesting(&mut self, node: usize) -> bool {
        if let Some(ot) = self.open_track.as_mut() { ot.disqualified = true; }
        if let Some(oc) = &self.open_cycle {
            if oc.node != node { self.disqualify_open("a cycle with a nested loop"); }
            return false;
        }
        if let Some(os) = &self.open_sequence {
            if os.node != node { self.disqualify_open("a cycle with a nested loop"); }
            return false;
        }
        true
    }
}

impl PaintStateCycleLayersExt for paint_state::PaintState {
    /// Closes an ordinary layer at `start`: captures its lone primitive before `end_layer` when
    /// it belongs to the open opacity-cycle subtree, runs `end_layer`, and either completes the
    /// cycle slot or shifts recorded slots on a fold. Returns `true` when `end_layer` removed the
    /// layer marker (`instances.len() < before`).
    fn end_paint_layer(
        &mut self, tree: &crate::runtime::types::TreeState, instances: &mut Vec<Instance>,
        surfaces: &mut [crate::render::PaintSurfaceDraw], marks: &mut Vec<u32>,
        start: usize, surface_start: usize,
    ) -> bool {
        let before = instances.len();
        let opacity = instances[start].fill[3];
        let is_cycle = self.keep.or_init().cycles.open_cycle.as_ref().is_some_and(|oc| oc.layer_start == start);
        let is_sequence = !is_cycle && self.keep.or_init().cycles.open_sequence.as_ref().is_some_and(|os| os.layer_start == start);
        let is_track = !is_cycle && !is_sequence && self.keep.or_init().cycles.open_track.as_ref().is_some_and(|ot| ot.layer_start == start);
        let primitives = before - start - 1;
        if primitives == 0 && surfaces.len() == surface_start {
            let p3 = instances[start].params[3];
            let matched = if p3 == crate::render::LAYER_MASK_PARAM {
                if self.layer_masks.last().is_some_and(|m| m.layer_instance as usize == start) { self.layer_masks.pop(); }
                true
            } else if p3 == crate::render::LAYER_MOTION_BLUR_PARAM {
                if self.layer_motion_blurs.last().is_some_and(|m| m.layer_instance as usize == start) { self.layer_motion_blurs.pop(); }
                true
            } else if p3 == crate::render::LAYER_SCROLL_FADE_BLUR_PARAM {
                if self.layer_scroll_fade_blurs.last().is_some_and(|m| m.layer_instance as usize == start) { self.layer_scroll_fade_blurs.pop(); }
                true
            } else if p3 == crate::render::LAYER_DROP_SHADOW_PARAM {
                if self.layer_drop_shadows.last().is_some_and(|m| m.layer_instance as usize == start) { self.layer_drop_shadows.pop(); }
                true
            } else if p3 == crate::render::LAYER_RENDER_EFFECT_PARAM {
                if self.layer_render_effects.last().is_some_and(|m| m.layer_instance as usize == start) { self.layer_render_effects.pop(); }
                true
            } else {
                false
            };
            if matched {
                instances.pop();
                if marks.len() > start { marks.pop(); }
                return true;
            }
        }
        if instances[start].params[3] == crate::render::LAYER_SCROLL_FADE_BLUR_PARAM
            && let Some(draw) = self.layer_scroll_fade_blurs.iter_mut().rev().find(|d| d.layer_instance as usize == start)
            && !draw.exempt_ranges.is_empty()
        {
            draw.refresh_hash();
            instances[start].uv = crate::render::pack_u64_f32(draw.state_hash);
        }
        let unscaled = ((is_cycle || is_sequence || is_track) && (1..=8).contains(&primitives)).then(|| {
            let mut buf: [Instance; 8] = [bytemuck::Zeroable::zeroed(); 8];
            buf[..primitives].copy_from_slice(&instances[start + 1..start + 1 + primitives]);
            (buf, primitives)
        });
        crate::render::end_layer(instances, surfaces, marks, start, surface_start);
        let folded = instances.len() < before;
        if folded {
            self.shift_selection_rect_indices_signed(start + 1, -1);
            crate::runtime::paint::slots::shift_effect_backdrops_folded(&mut self.effect_backdrops, start);
            crate::runtime::paint::slots::shift_backdrop_filters_folded(&mut self.backdrop_filters, instances, start);
            if (is_cycle || is_sequence || is_track) && primitives > 1 {
                self.keep.or_insert().cycles.exclude_multi_fold_geometry_slots(start);
            }
        }
        if is_cycle {
            self.finish_cycle_layer(tree, instances, surfaces.len(), start, before, primitives, folded, unscaled);
        } else if is_sequence {
            sequence::finish_layer(self, tree, instances, surfaces.len(), start, before, primitives, folded, unscaled);
        } else if is_track {
            self.finish_track_layer(tree, instances, surfaces.len(), start, before, primitives, folded, unscaled);
        } else if folded {
            self.keep.or_insert().cycles.layer_folded(start, primitives, opacity);
        }
        folded
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_cycle_layer(
        &mut self, tree: &crate::runtime::types::TreeState, instances: &[Instance], surfaces_len: usize,
        start: usize, before: usize, primitives: usize, folded: bool, unscaled: Option<([Instance; 8], usize)>,
    ) {
        let Some(oc) = self.keep.or_insert().cycles.open_cycle.take() else { return };
        if let Some(why) = oc.disqualified {
            self.keep.or_insert().cycles.note_missed(why);
            return;
        }
        if self.keep.or_init().cycles.icons.len() != oc.icon_start {
            self.keep.or_insert().cycles.note_missed("a cycle with a nested loop");
            return;
        }
        if surfaces_len != oc.surface_start
            || self.materials.len() != oc.material_start
            || self.element_shaders.len() != oc.shader_start || self.layer_masks.len() != oc.mask_start || self.layer_motion_blurs.len() != oc.motion_blur_start || self.layer_scroll_fade_blurs.len() != oc.scroll_fade_blur_start || self.layer_drop_shadows.len() != oc.drop_shadow_start || self.layer_render_effects.len() != oc.render_effect_start || self.backdrop_filters.len() != oc.backdrop_filter_start || self.effect_backdrops.len() != oc.effect_backdrop_start
        {
            self.keep.or_insert().cycles.note_missed("a cycle in a layer");
            return;
        }
        let mut has_rewind_target = tree.node(oc.node).key.is_some() || tree.node(oc.node).trace_name.is_some();
        let mut descendants = Vec::with_capacity(oc.end.saturating_sub(oc.node + 1));
        let mut sub = crate::runtime::paint::helpers::SameBandSubtree::descendants(tree, oc.node);
        while let Some(j) = sub.next(tree) { let m = tree.node(j);
            if m.looping.is_some() || m.vis.cold.get().is_some_and(|c| c.dot_cycle.is_some()) {
                self.keep.or_insert().cycles.note_missed("a cycle with a nested loop");
                return;
            }
            if m.vis_flags.raise() || m.above.is_some() || m.matched.is_some() || self.is_lifted_anchor(j) {
                self.keep.or_insert().cycles.note_missed("a cycle with a lifted child");
                return;
            }
            if node_takes_input(m) {
                self.keep.or_insert().cycles.note_missed("a cycle that takes input");
                return;
            }
            let inh = self.inh_scratch[j];
            let im = self.inh_mod_of(&inh);
            if node_blocks_cycle(m) || inh.in_cache() || inh.skip_paint() || im.turn != 0 || self.inh_cold_of(&inh).blur != 0.0 {
                self.keep.or_insert().cycles.note_missed("a cycle in a layer");
                return;
            }
            let op_scale = inh.opacity / oc.painted_v;
            let hit_scale = if im.hit_opacity == inh.opacity { op_scale } else { im.hit_opacity / oc.painted_v };
            if !op_scale.is_finite() || !hit_scale.is_finite() { return; }
            if !inh.anchor_hidden() {
                let shown = inh.opacity > 0.001;
                let stable = if shown { op_scale * oc.min_stop > 0.001 } else { op_scale * oc.max_stop <= 0.001 };
                if !stable {
                    self.keep.or_insert().cycles.note_missed("a cycle that shows or hides a child");
                    return;
                }
            }
            has_rewind_target |= m.key.is_some() || m.trace_name.is_some();
            descendants.push((j, op_scale, hit_scale));
        }
        let kind = if folded {
            if primitives == 0 {
                SlotKind::Instances(Vec::new())
            } else if let Some((buf, count)) = unscaled {
                let Some(items) = buf[..count]
                    .iter()
                    .enumerate()
                    .map(|(k, u)| SavedInst::from_unscaled(start + k, u))
                    .collect::<Option<Vec<_>>>()
                else {
                    self.keep.or_insert().cycles.note_missed("a cycle in a layer");
                    return;
                };
                SlotKind::Instances(items)
            } else {
                self.keep.or_insert().cycles.note_missed("a cycle in a layer");
                return;
            }
        } else {
            // Layer remained open: ensure every primitive inside is a plain GPU record (no cached,
            // shaded, blurred, or turned nested layer, effect slot, or backdrop blur).
            let ok = instances.get(start).is_some_and(|q| q.kind() == Some(crate::render::Kind::Layer))
                && instances.get(before).is_some_and(|q| q.kind() == Some(crate::render::Kind::LayerEnd))
                && instances[start + 1..before].iter().all(|q| match q.kind() {
                    Some(crate::render::Kind::Effect | crate::render::Kind::BackdropBlur) | None => false,
                    Some(crate::render::Kind::Layer) => q.params[3] == 0.0 && q.params[2] == 0.0 && q.border[1] == 0.0,
                    Some(_) => true,
                });
            if !ok {
                self.keep.or_insert().cycles.note_missed("a cycle in a layer");
                return;
            }
            SlotKind::Layer { at: start, end: before, rect: oc.rect }
        };
        let root_inh = self.inh_scratch[oc.node];
        let root_hit_op = self.inh_mod_of(&root_inh).hit_opacity;
        let hit_scale = if root_hit_op == root_inh.opacity { oc.opacity_scale } else { root_hit_op / oc.painted_v };
        if !hit_scale.is_finite() { return; }
        let rewind_exact = !has_rewind_target
            || (oc.opacity_scale == 1.0
                && descendants.iter().all(|&(j, op_scale, _)| {
                    !(tree.node(j).key.is_some() || tree.node(j).trace_name.is_some()) || op_scale == 1.0
                }));
        self.keep.or_insert().cycles.has_keyed_cycle |= has_rewind_target;
        self.keep.or_insert().cycles.has_inexact_rewind_cycle |= !rewind_exact;
        self.keep.or_insert().cycles.slots.push(Slot {
            node: oc.node, curve: oc.curve, scale: oc.scale, opacity_scale: oc.opacity_scale,
            hit_scale, paint_scale: None, kind, descendants, has_rewind_target, rewind_exact,
        });
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateCycleLayersExt {
    fn end_paint_layer(&mut self, tree: &crate::runtime::types::TreeState, instances: &mut Vec<Instance>, surfaces: &mut [crate::render::PaintSurfaceDraw], marks: &mut Vec<u32>, start: usize, surface_start: usize) -> bool;
    fn finish_cycle_layer(&mut self, tree: &crate::runtime::types::TreeState, instances: &[Instance], surfaces_len: usize, start: usize, before: usize, primitives: usize, folded: bool, unscaled: Option<([Instance; 8], usize)>);
}

impl PaintCycleLayersCoreExt for RuntimeCore {
    /// Records an open `KIND_LAYER` for an isolated `OpacityCycle` node so `end_paint_layer` can
    /// turn it into a cycle slot (either open layer or folded single primitive) once its subtree
    /// completes.
    fn maybe_open_cycle_layer(&mut self, info: CycleLayerOpen) {
        let n = self.tree.node(info.node);
        let curve = match n.looping.as_ref().map(|l| l.kind) {
            Some(rune_motion::LoopKind::OpacityCycle(curve)) => curve,
            Some(rune_motion::LoopKind::Sequence(seq)) => {
                if self.paint.keep.or_insert().cycles.check_cycle_nesting(info.node) {
                    sequence::maybe_open_layer(self, &info, seq);
                }
                return;
            }
            _ => {
                self.maybe_open_track_layer(&info);
                return;
            }
        };
        if !self.paint.keep.or_insert().cycles.check_cycle_nesting(info.node) { return; }
        if self.motion.loop_held(n.id, self.reduced_motion) || !n.a11y.hidden || !info.visible || !info.loop_vis || info.blocked_layer
            || self.paint.keep.or_init().cycles.open.is_some() || !self.motion.flying.is_empty()
            || n.vis.layer_opacity != 1.0 || n.vis.paint_alpha != 1.0
            || node_takes_input(n) || node_blocks_cycle(n)
        {
            return;
        }
        let Some(v) = info.loop_value.filter(|&v| v > 0.0 && v.is_finite()) else { return };
        let Some((min_stop, max_stop)) = valid_stops(curve) else { return };
        let scale = info.base_own * info.pinh_paint_opacity;
        if !(info.base_opacity > 0.0 && info.base_opacity * min_stop > 0.001 && scale > 0.0 && scale * min_stop > 0.001) {
            return;
        }
        let Some(end) = dense_subtree_end(self, info.node) else { return };
        let cycles = &mut self.paint.keep.or_insert().cycles;
        let icon_start = cycles.icons.len();
        cycles.open_cycle = Some(OpenCycle {
            node: info.node, end, layer_start: info.layer_start, curve, scale,
            opacity_scale: info.base_opacity, painted_v: v, min_stop, max_stop,
            icon_start, surface_start: self.surfaces.len(),
            material_start: self.paint.materials.len(), shader_start: self.paint.element_shaders.len(),
            mask_start: self.paint.layer_masks.len(), motion_blur_start: self.paint.layer_motion_blurs.len(),
            scroll_fade_blur_start: self.paint.layer_scroll_fade_blurs.len(), drop_shadow_start: self.paint.layer_drop_shadows.len(), render_effect_start: self.paint.layer_render_effects.len(), backdrop_filter_start: self.paint.backdrop_filters.len(), effect_backdrop_start: self.paint.effect_backdrops.len(), rect: info.rect, disqualified: None,
        });
    }

    /// Records an un-isolated `OpacityCycle` leaf node's emitted instances (text, fill + text,
    /// static icon, border, dashed border, pixels, or empty leaf) for `loop_step`.
    #[cold]
    #[inline(never)]
    fn maybe_record_leaf_cycle(&mut self, info: LeafCycleInfo) {
        let n = self.tree.node(info.node);
        let curve = match n.looping.as_ref().map(|l| l.kind) {
            Some(rune_motion::LoopKind::OpacityCycle(curve)) => curve,
            Some(rune_motion::LoopKind::Sequence(seq)) => {
                if self.paint.keep.or_insert().cycles.check_cycle_nesting(info.node) {
                    sequence::maybe_record_leaf(self, &info, seq);
                }
                return;
            }
            _ => {
                self.maybe_record_leaf_track(&info);
                return;
            }
        };
        if !self.paint.keep.or_insert().cycles.check_cycle_nesting(info.node) { return; }
        if !info.eligible || self.motion.loop_held(n.id, self.reduced_motion) || !n.a11y.hidden
            || self.paint.keep.or_init().cycles.open.is_some()
            || self.paint.node_animated_icon || self.paint.keep.or_init().cycles.icons.len() != info.icon_start
            || n.vis.layer_opacity != 1.0 || n.vis.paint_alpha != 1.0
            || !n.vis.shadows.is_empty() || self.motion.has_retreating_shadows(n.id) || n.vis.outline.is_some()
            || n.vis.has_shape() || n.vis.grid.is_some()
            || node_takes_input(n) || node_blocks_cycle(n)
            || n.text_spec().is_some_and(|t| t.positioned().is_some())
        {
            return;
        }
        let Some(v) = info.loop_value.filter(|&v| v > 0.0 && v.is_finite()) else { return };
        let Some((min_stop, max_stop)) = valid_stops(curve) else { return };
        let paint_scale = info.base_own * info.pinh_paint_opacity;
        let scale = paint_scale * info.hairline_alpha;
        if !(info.o > 0.0 && info.base_opacity > 0.0 && info.base_opacity * min_stop > 0.001
            && paint_scale * min_stop > 0.001 && scale * min_stop > 0.001 && (info.o - v * scale).abs() <= 1e-4)
        {
            return;
        }
        if info.has_area
            && (!alpha_stable(info.fill_base[3], scale, min_stop, max_stop)
                || !alpha_stable(info.border_base_a, scale, min_stop, max_stop))
        {
            return;
        }
        let end = self.instances.len();
        let mut items = Vec::with_capacity(end.saturating_sub(info.primitive_start));
        for idx in info.primitive_start..end {
            let inst = &self.instances[idx];
            let is_box_ring = idx < info.content_start;
            let scale_params_w = is_box_ring || inst.params[0] > 0.0;
            let Some(saved) = SavedInst::from_scaled(idx, inst, info.o, scale_params_w, is_box_ring) else { return };
            items.push(saved);
        }
        let has_rewind_target = n.key.is_some() || n.trace_name.is_some();
        let rewind_exact = !has_rewind_target || info.base_opacity == 1.0;
        self.paint.keep.or_insert().cycles.has_keyed_cycle |= has_rewind_target;
        self.paint.keep.or_insert().cycles.has_inexact_rewind_cycle |= !rewind_exact;
        self.paint.keep.or_insert().cycles.slots.push(Slot {
            node: info.node, curve, scale, opacity_scale: info.base_opacity, hit_scale: info.base_opacity,
            paint_scale: Some(paint_scale), kind: SlotKind::Instances(items), descendants: Vec::new(),
            has_rewind_target, rewind_exact,
        });
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintCycleLayersCoreExt {
    fn maybe_open_cycle_layer(&mut self, info: CycleLayerOpen);
    fn maybe_record_leaf_cycle(&mut self, info: LeafCycleInfo);
}
