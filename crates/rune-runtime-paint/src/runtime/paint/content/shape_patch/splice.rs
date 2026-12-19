//! Validates and applies the in-place splice of dirty `El::shape_with_rev` leaves (see the
//! parent module).

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use std::iter::repeat_n;

use crate::render::Kind;
use crate::runtime::paint::keep::cycle::dot_cycle::KeptDotKind;

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub enum SplicePass {
    PromoteHeldPaint,
    PassiveFrame,
}

struct PreparedSplice {
    node_idx: usize,
    node_id: NodeId,
    node_epoch: u32,
    rev: u64,
    active: bool,
    painted: bool,
    in_layer: bool,
    new_overlaps: bool,
    shape_flags: crate::runtime::paint::shape::ShapeEmitFlags,
    base_start: usize,
    base_end: usize,
    abs_start: usize,
    abs_end: usize,
    scratch_start: usize,
    scratch_end: usize,
    mark: u32,
}

impl PreparedSplice {
    #[inline]
    fn unpainted(
        node_idx: usize,
        node_id: NodeId,
        node_epoch: u32,
        rev: u64,
        active: bool,
    ) -> Self {
        Self {
            node_idx,
            node_id,
            node_epoch,
            rev,
            active,
            painted: false,
            in_layer: false,
            new_overlaps: false,
            shape_flags: Default::default(),
            base_start: 0,
            base_end: 0,
            abs_start: 0,
            abs_end: 0,
            scratch_start: 0,
            scratch_end: 0,
            mark: 0,
        }
    }
}

fn shift_u32(v: u32, delta: isize) -> u32 {
    (v as isize + delta) as u32
}

impl PaintContentShapePatchSpliceCoreExt for RuntimeCore {
    fn is_unlifted_shape_leaf(&self, i: usize) -> bool {
        let Some(n) = self.tree.nodes.get(i) else {
            return false;
        };
        if n.vis.paint_order != 0
            || n.vis_flags.raise()
            || self.paint.is_lifted_anchor(i)
            || self
                .paint
                .keep.or_init()
                .recs
                .get(i)
                .is_none_or(|r| r.capture_slot() != 0)
        {
            return false;
        }
        let mut cur = n.parent();
        while let Some(p) = cur {
            let Some(pn) = self.tree.nodes.get(p) else {
                return false;
            };
            if pn.vis_flags.raise() || self.paint.is_lifted_anchor(p) {
                return false;
            }
            cur = pn.parent();
        }
        true
    }

    /// Attempts to splice every dirty `El::shape_with_rev` leaf node directly into
    /// `self.instances` in [`crate::el::PassiveShapeMode::Live`], avoiding a second full-tree
    /// `build()`. Validates all dirty nodes before mutating any state so a fallback to
    /// `self.build()` starts cleanly.
    fn try_splice_dirty_versioned_shapes_impl(&mut self) -> bool {
        self.splice_versioned_leaves(SplicePass::PromoteHeldPaint)
    }

    /// The splice is this frame's only paint pass. Leave concurrently published active
    /// shapes to their revision-snapshot path and certify uploads against the previous frame.
    fn try_splice_passive_frame_impl(&mut self) -> bool {
        self.splice_versioned_leaves(SplicePass::PassiveFrame)
    }

    fn splice_versioned_leaves(&mut self, pass: SplicePass) -> bool {
        let retained_active = self.paint.has_active_retained_layers();
        let has_loops = self.paint.fast.get().is_some_and(|fast| fast.had_painted_loop) || self.paint.animated_icons_shown();
        if !self.quiet_splice_frame_preconditions() {
            return false;
        }
        let base_len = if retained_active {
            let Some(bridge) = self.paint.present.as_deref() else {
                return false;
            };
            if self.track_marks
                && bridge
                    .base_marks
                    .as_ref()
                    .is_none_or(|m| m.len() != bridge.base_instances.len())
            {
                return false;
            }
            bridge.base_instances.len()
        } else {
            self.instances.len()
        };
        let (_paint_time, _blend) = (
            crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Paint),
            crate::theme::scope(self.paint.srgb_blend),
        );
        let s = self.env.scale;
        let scale_bits = s.to_bits();
        let srgb = self.paint.srgb_blend;
        let inst_len = self.instances.len();
        let mut scratch = self.paint.fast.get_mut().map_or_else(Vec::new, |fast| std::mem::take(&mut fast.splice_scratch));
        scratch.clear();
        let mut patches: Vec<PreparedSplice> =
            Vec::with_capacity(self.tree.versioned_shape_nodes.len());
        let mut ok = true;

        for &i in &self.tree.versioned_shape_nodes {
            let Some(n) = self.tree.nodes.get(i) else {
                ok = false;
                break;
            };
            let Some(sb) = n.vis.cold.get().and_then(|vc| vc.shape_builder.as_ref()) else {
                ok = false;
                break;
            };
            if self.shape_painted_rev(n.id, n.epoch) == Some(sb.current_rev()) {
                continue;
            }
            if pass == SplicePass::PassiveFrame && sb.is_active() {
                ok = false;
                break;
            }
            let Some((rec_id, rec_end, rec_inst, rec_inh, rec_keep)) =
                self.paint.keep.or_init().leaf_splice_info(i)
            else {
                ok = false;
                break;
            };
            let Some(&slot) = self.paint.fast.get().and_then(|fast| fast.shape_slots.get(&n.id)) else {
                ok = false;
                break;
            };
            if rec_id != n.id
                || rec_end as usize != i + 1
                || slot.epoch != n.epoch
                || slot.inh != rec_inh
                || slot.scale_bits != scale_bits
                || slot.srgb != srgb
                || slot.in_open_cycle
                || slot.in_retained_capture
                || self.scene.presented(n.id).is_none()
                || self
                    .paint
                    .inh_scratch
                    .get(i)
                    .is_none_or(|inh| inh.in_cache() || inh.skip_paint() || inh.anchor_hidden())
            {
                ok = false;
                break;
            }
            if !slot.painted {
                if slot.isolate_sensitive
                    || rec_inst[0] != rec_inst[1]
                    || self.paint.seen.get(i).copied() != Some(false)
                {
                    ok = false;
                    break;
                }
                patches.push(PreparedSplice::unpainted(
                    i,
                    n.id,
                    n.epoch,
                    sb.current_rev(),
                    sb.is_active(),
                ));
                continue;
            }
            if !rec_keep {
                ok = false;
                break;
            }
            let base_start = rec_inst[0].saturating_add(slot.rel_inst[0]) as usize;
            let base_end = rec_inst[0].saturating_add(slot.rel_inst[1]) as usize;
            if base_start > base_end
                || base_end > rec_inst[1] as usize
                || rec_inst[1] as usize > base_len
            {
                ok = false;
                break;
            }
            let old_len = base_end - base_start;
            let (abs_start, abs_end) = if retained_active {
                let Some(bridge) = self.paint.present.as_deref() else {
                    ok = false;
                    break;
                };
                if old_len == 0 {
                    (0, 0)
                } else {
                    if !bridge.shifts.range_is_contiguous(base_start, base_end) {
                        ok = false;
                        break;
                    }
                    let cs = bridge.shifts.offset_for(base_start as u32) as usize;
                    let ce = cs.saturating_add(old_len);
                    if ce > inst_len {
                        ok = false;
                        break;
                    }
                    (cs, ce)
                }
            } else {
                (base_start, base_end)
            };
            // Freshly emitted scratch instances are untagged; fall back when inside a spatial scope.
            if self.paint.spatial.cur_sid_of(i) != 0
                || (has_loops
                    && self
                        .paint
                        .keep.or_init()
                        .cycles
                        .shape_conflicts_with_step_slots(i, abs_start, abs_end))
                || self.scene.get(n.id, P_TRIM) != slot.emit.trim
            {
                ok = false;
                break;
            }
            sb.clear_frame_rev();
            let new_shape = sb.resolve(slot.emit.shape_size, s, crate::el::PassiveShapeMode::Live);
            let spliced_rev = sb.take_resolved_rev().unwrap_or_else(|| sb.current_rev());
            let new_overlaps = new_shape.as_deref().is_some_and(crate::Shape::overlaps);
            if slot.isolate_sensitive && new_overlaps != slot.had_overlaps {
                ok = false;
                break;
            }
            if new_shape.as_deref().is_some_and(shape_uses_outlines) {
                ok = false;
                break;
            }
            let scratch_start = scratch.len();
            let shape_flags = new_shape.as_deref().map_or_else(Default::default, |shape| {
                emit_shape_instances(&mut scratch, shape, &slot.emit, s, srgb, None)
            });
            let scratch_end = scratch.len();
            if scratch[scratch_start..scratch_end]
                .iter()
                .any(|q| q.kind() == Some(Kind::Glyph) && q.radii[3] > 0.0)
            {
                ok = false;
                break;
            }
            let new_len = scratch_end - scratch_start;
            let base_insts = if retained_active {
                self.paint
                    .present
                    .as_deref()
                    .map_or(self.instances.as_slice(), |b| b.base_instances.as_slice())
            } else {
                self.instances.as_slice()
            };
            let wrapped_in_layer = base_start > 0
                && base_insts
                    .get(base_start - 1)
                    .is_some_and(|q| q.kind() == Some(Kind::Layer))
                && base_insts
                    .get(base_end)
                    .is_some_and(|q| q.kind() == Some(Kind::LayerEnd));
            if new_len != old_len {
                let out_of_preorder = self.paint.fast.get().is_some_and(|fast| fast.last_build_tree_order)
                    || self.tree.has_raise
                    || self.paint.has_lifted_anchors();
                if !self.is_unlifted_shape_leaf(i)
                    || (old_len == 0 && out_of_preorder)
                    || self
                        .paint
                        .keep.or_init()
                        .cycles
                        .shape_conflicts_with_step_slots(i, abs_start, abs_end)
                {
                    ok = false;
                    break;
                }
                let splits_dot_cycle = self.paint.keep.or_init().dot_cycles.iter().any(|kd| {
                    if self
                        .paint
                        .keep.or_init()
                        .recs
                        .get(kd.node)
                        .is_none_or(|r| r.capture_slot() != 0)
                    {
                        return false;
                    }
                    match &kd.kind {
                        KeptDotKind::Gpu(g) => {
                            let dc_start = g.slot.first_inst;
                            let dc_end = dc_start.saturating_add(g.slot.count);
                            if old_len == 0 {
                                base_start > dc_start && base_start < dc_end
                            } else {
                                base_start < dc_end && dc_start < base_end
                            }
                        }
                        KeptDotKind::Ca(cand) => {
                            old_len > 0
                                && base_start < cand.after_instance
                                && cand.after_instance < base_end
                        }
                    }
                });
                if splits_dot_cycle {
                    ok = false;
                    break;
                }
                if slot.in_open_layer && (old_len <= 1 || new_len <= 1) {
                    ok = false;
                    break;
                }
                if wrapped_in_layer && (old_len <= 1 || new_len <= 1) {
                    ok = false;
                    break;
                }
                if old_len == 0
                    && (retained_active
                        || !self.surfaces.is_empty()
                        || !self.paint.element_shaders.is_empty()
                        || !self.paint.layer_masks.is_empty()
                        || !self.paint.layer_motion_blurs.is_empty()
                        || !self.paint.layer_scroll_fade_blurs.is_empty()
                        || !self.paint.layer_drop_shadows.is_empty()
                        || !self.paint.backdrop_filters.is_empty()
                        || !self.paint.effect_backdrops.is_empty())
                {
                    ok = false;
                    break;
                }
            } else if wrapped_in_layer && old_len == 1 {
                ok = false;
                break;
            }
            apply_shape_post(&mut scratch[scratch_start..scratch_end], &slot.post, srgb);
            if slice_overlaps_host_dot_cycles(
                &scratch[scratch_start..scratch_end],
                self.paint.host_dot_cycles(),
            ) || slice_overlaps_host_carets(
                &scratch[scratch_start..scratch_end],
                self.paint.host_carets(),
            ) {
                ok = false;
                break;
            }
            patches.push(PreparedSplice {
                node_idx: i,
                node_id: n.id,
                node_epoch: n.epoch,
                rev: spliced_rev,
                active: sb.is_active(),
                painted: true,
                in_layer: slot.in_open_layer || wrapped_in_layer,
                new_overlaps,
                shape_flags,
                base_start,
                base_end,
                abs_start,
                abs_end,
                scratch_start,
                scratch_end,
                mark: slot.post.mark,
            });
        }

        if !ok {
            scratch.clear();
            if scratch.capacity() > 0 { self.paint.fast.or_insert().splice_scratch = scratch; }
            return false;
        }

        let (pre_paint, pre_len) = (self.paint_count(), self.instances.len());
        self.paint.passive_shape_mode = crate::el::PassiveShapeMode::Live;
        // Apply highest instance offset first so earlier `abs_start..abs_end` and
        // `base_start..base_end` spans stay valid even under `last_build_tree_order`.
        rune_core::sort::small_sort_unstable_by(&mut patches, |a, b| {
            (b.painted, b.abs_start, b.node_idx) < (a.painted, a.abs_start, a.node_idx)
        });
        let mut any_active = false;
        let mut any_delta = false;
        let mut any_neg_delta = false;
        let mut any_in_layer = false;
        let mut dirty_min = pre_len;
        let mut dirty_max_end = 0usize;
        for p in &patches {
            any_active |= p.active;
            let new_slice = &scratch[p.scratch_start..p.scratch_end];
            if p.painted {
                let old_len = p.abs_end - p.abs_start;
                let new_len = new_slice.len();
                let delta = new_len as isize - old_len as isize;
                if old_len > 0 || new_len > 0 {
                    any_delta |= delta != 0;
                    any_in_layer |= p.in_layer;
                    dirty_min = dirty_min.min(p.abs_start);
                    if !any_delta {
                        dirty_max_end = dirty_max_end.max(p.abs_end);
                    }
                }
                if delta == 0 {
                    if !new_slice.is_empty() {
                        self.instances[p.abs_start..p.abs_end].copy_from_slice(new_slice);
                        if self.track_marks {
                            self.marks[p.abs_start..p.abs_end].fill(p.mark);
                        }
                    }
                } else {
                    self.instances
                        .splice(p.abs_start..p.abs_end, new_slice.iter().copied());
                    if self.track_marks {
                        self.marks
                            .splice(p.abs_start..p.abs_end, repeat_n(p.mark, new_len));
                    }
                    #[cfg(feature = "media")]
                    for surface in &mut self.surfaces {
                        if surface.before_instance as usize >= p.abs_end {
                            surface.before_instance = shift_u32(surface.before_instance, delta);
                        }
                    }
                    for draw in &mut self.paint.element_shaders {
                        if draw.layer_instance as usize >= p.abs_end {
                            draw.layer_instance = shift_u32(draw.layer_instance, delta);
                        }
                    }
                    for draw in &mut self.paint.layer_masks {
                        if draw.layer_instance as usize >= p.abs_end {
                            draw.layer_instance = shift_u32(draw.layer_instance, delta);
                        }
                    }
                    for draw in &mut self.paint.layer_motion_blurs {
                        if draw.layer_instance as usize >= p.abs_end {
                            draw.layer_instance = shift_u32(draw.layer_instance, delta);
                        }
                    }
                    for draw in &mut self.paint.layer_scroll_fade_blurs {
                        if draw.layer_instance as usize >= p.abs_end {
                            draw.layer_instance = shift_u32(draw.layer_instance, delta);
                        }
                        for ex in &mut draw.exempt_ranges {
                            if ex.start as usize >= p.abs_end {
                                ex.start = shift_u32(ex.start, delta);
                            }
                            if ex.end as usize >= p.abs_end {
                                ex.end = shift_u32(ex.end, delta);
                            }
                        }
                    }
                    for draw in &mut self.paint.layer_drop_shadows {
                        if draw.layer_instance as usize >= p.abs_end {
                            draw.layer_instance = shift_u32(draw.layer_instance, delta);
                        }
                    }
                    for draw in &mut self.paint.backdrop_filters {
                        if draw.instance as usize >= p.abs_end {
                            draw.instance = shift_u32(draw.instance, delta);
                        }
                    }
                    for draw in &mut self.paint.effect_backdrops {
                        if draw.at as usize >= p.abs_end {
                            draw.at = shift_u32(draw.at, delta);
                        }
                    }
                    self.paint
                        .shift_selection_rect_indices_signed(p.abs_end, delta);
                    if let Some(slot) = self.paint.fast.get_mut().and_then(|fast| fast.shape_slots.get_mut(&p.node_id)) {
                        slot.rel_inst[1] = shift_u32(slot.rel_inst[1], delta);
                    }
                    {
                        let k = self.paint.keep.or_insert();
                        for kd in &mut k.dot_cycles {
                            if k.recs.get(kd.node).is_none_or(|r| r.capture_slot() != 0) {
                                continue;
                            }
                            match &mut kd.kind {
                                KeptDotKind::Gpu(g) => {
                                    if g.slot.first_inst >= p.base_end {
                                        g.slot.first_inst =
                                            (g.slot.first_inst as isize + delta) as usize;
                                    }
                                }
                                KeptDotKind::Ca(cand) => {
                                    if cand.after_instance > p.base_end
                                        || (cand.after_instance == p.base_end
                                            && (old_len > 0 || kd.node > p.node_idx))
                                    {
                                        cand.after_instance =
                                            (cand.after_instance as isize + delta) as usize;
                                    }
                                }
                            }
                        }
                    }
                    if delta > 0 {
                        let d = delta as usize;
                        self.paint.keep.or_insert().cycles.shift_after(p.abs_end, d);
                        if let Some(cp) = self.paint.keep.or_insert().cycles.caret_pulse.as_mut() {
                            for (idx, _) in &mut cp.rects {
                                if *idx >= p.abs_end {
                                    *idx += d;
                                }
                            }
                        }
                    } else {
                        any_neg_delta = true;
                    }
                }
                if retained_active && let Some(bridge) = self.paint.present.as_deref_mut() {
                    bridge.splice_base_instances(
                        p.base_start,
                        p.base_end,
                        new_slice,
                        self.track_marks.then_some(p.mark),
                    );
                }
                if let Some(slot) = self.paint.fast.get_mut().and_then(|fast| fast.shape_slots.get_mut(&p.node_id)) {
                    slot.had_overlaps = p.new_overlaps;
                }
                self.paint
                    .fast
                    .or_insert()
                    .record_painted_rev(p.node_id, p.node_epoch, p.rev);
                if self.track_marks && p.mark != 0 && new_len > 0 {
                    self.paint.has_compositor_markers = true;
                }
                if delta != 0 && old_len > 0 {
                    let be = p.base_end as u32;
                    let k = self.paint.keep.or_insert();
                    for rec in k.recs.iter_mut() {
                        if rec.capture_slot() != 0 {
                            continue;
                        }
                        if rec.inst_start >= be {
                            rec.shift_inst(&mut k.rec_extras, delta);
                        }
                    }
                    let mut relocated = false;
                    let mut cur = Some(p.node_idx);
                    while let Some(idx) = cur {
                        if let Some(rec) = k.recs.get_mut(idx) {
                            if rec.capture_slot() == 0 && rec.inst_end(&k.rec_extras) >= be {
                                let new_end = shift_u32(rec.inst_end(&k.rec_extras), delta);
                                relocated |= rec.set_inst_end(&mut k.rec_extras, new_end);
                            }
                            if relocated {
                                rec.set_kept_copy(false);
                            }
                        }
                        cur = self.tree.nodes.get(idx).and_then(|n| n.parent());
                    }
                    self.apply_keep_leaf_splice(p.node_idx, 0, new_slice, p.rev, p.shape_flags);
                } else {
                    self.apply_keep_leaf_splice(p.node_idx, delta, new_slice, p.rev, p.shape_flags);
                }
            } else {
                self.paint
                    .fast
                    .or_insert()
                    .record_painted_rev(p.node_id, p.node_epoch, p.rev);
                self.apply_keep_leaf_splice(p.node_idx, 0, &[], p.rev, Default::default());
            }
            if let Some(sb) = self
                .tree
                .nodes
                .get(p.node_idx)
                .and_then(|n| n.vis.cold.get())
                .and_then(|vc| vc.shape_builder.as_ref())
            {
                sb.mark_live_painted_at(p.rev);
            }
        }
        if any_delta {
            dirty_max_end = usize::MAX;
        }
        if any_in_layer {
            for p in &patches {
                if p.painted
                    && p.in_layer
                    && (p.abs_start < p.abs_end || p.scratch_start < p.scratch_end)
                {
                    let (lo, hi) =
                        self.outer_layer_bounds_for_node(p.node_idx, p.abs_start, p.abs_end);
                    dirty_min = dirty_min.min(lo);
                    if !any_delta {
                        dirty_max_end = dirty_max_end.max(hi);
                    }
                }
            }
        }
        if any_active {
            if let Some(fast) = self.paint.fast.get_mut() { fast.clear_idle_stamp(); }
        }
        // Advance `cycles.paint` so web `arm_cycle` / renderer `held_paint` never reuse a
        // pre-splice paint id; preserve `CyclePaint` slots when zero-shift spliced beside loops.
        if has_loops && !any_neg_delta {
            self.paint.keep.or_insert().cycles.bump_paint();
        } else {
            self.paint.keep.or_insert().cycles.begin(self.commit.commits);
        }
        self.finish_upload_prefix_splice(
            (pre_paint, pre_len),
            (dirty_min, dirty_max_end),
            any_delta,
            false,
            pass == SplicePass::PromoteHeldPaint,
        );
        if pass == SplicePass::PassiveFrame {
            let total = self.tree.nodes.len();
            let misses = patches.len().min(total);
            self.paint.keep.or_insert().frame_hits = (total - misses).min(u32::MAX as usize) as u32;
            self.paint.keep.or_insert().frame_misses = misses.min(u32::MAX as usize) as u32;
        }
        scratch.clear();
        if scratch.capacity() > 0 { self.paint.fast.or_insert().splice_scratch = scratch; }
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.paint.fast.or_insert().last_repaint_spliced = true;
        }
        true
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintContentShapePatchSpliceCoreExt {
    fn is_unlifted_shape_leaf(&self, i: usize) -> bool;
    fn try_splice_dirty_versioned_shapes_impl(&mut self) -> bool;
    fn try_splice_passive_frame_impl(&mut self) -> bool;
    fn splice_versioned_leaves(&mut self, pass: SplicePass) -> bool;
}
