//! Certified same-offset unchanged GPU instance-prefix and suffix derivation from `PaintKeep`.
//!
//! At the end of [`RuntimeCore::build`], inspects the finalized `PaintKeep` tables in exact paint
//! order (`order_first` / `order_next` when `tree_order` is active) to certify the longest leading
//! `[0..prefix_len)` and trailing `[len - suffix_len .. len)` slices of `RuntimeCore::instances`
//! guaranteed bit-for-bit identical at identical offsets to the prior UI stream swapped into
//! `PaintKeep::instances`. In-place `loop_step` and `shape_with_rev` / `LiveShape` splices stay
//! synchronized with `Uploads::shadow_stamp` while clamping subsequent builds to unmutated slots.

#![forbid(unsafe_code)]

use super::*;

/// Maximum pre-child box instances compared on an open ancestor container along the root-to-dirty
/// spine (for example a window root's `.fill(bg)` background quad).
const MAX_ANCESTOR_BOX_INSTANCES: usize = 8;

#[inline]
fn f32_slice_bits_eq(a: &[f32], b: &[f32]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

#[inline]
fn inh_scalars(h: &Inh) -> [f32; 7] {
    [
        h.opacity,
        h.paint_opacity,
        h.hit_opacity,
        h.scale,
        h.dx,
        h.dy,
        h.group,
    ]
}

#[inline]
fn prev_inh_cold_of<'a>(k: &'a PaintKeep, h: &Inh) -> &'a InhCold {
    h.cold
        .checked_sub(1)
        .and_then(|idx| k.inh_cold.get(idx as usize))
        .unwrap_or(&InhCold::DEFAULT)
}

/// Bit-for-bit equality check on the full inherited state (`Inh` + `InhCold` + optional
/// `sticky_frame`) exported by container node `i` (previously `o`) to its children.
fn exported_inh_exact_eq(rt: &RuntimeCore, i: usize, o: usize) -> bool {
    let k = &rt.paint.keep;
    let (Some(cur), Some(prev)) = (rt.paint.inh_scratch.get(i), k.inh.get(o)) else {
        return false;
    };
    if cur.mark != prev.mark
        || cur.turn != prev.turn
        || cur.scale_motion != prev.scale_motion
        || cur.flags != prev.flags
        || !f32_slice_bits_eq(&inh_scalars(cur), &inh_scalars(prev))
        || !f32_slice_bits_eq(&cur.rigid, &prev.rigid)
    {
        return false;
    }
    let (cc, pc) = (rt.paint.inh_clips_of(cur), k.prev_inh_clips_of(prev));
    if !f32_slice_bits_eq(&cc.0, &pc.0) || !f32_slice_bits_eq(&cc.1, &pc.1) {
        return false;
    }
    let (cur_cold, prev_cold) = (rt.paint.inh_cold_of(cur), prev_inh_cold_of(k, prev));
    if !cur_cold.eq_sans_clip_spill(prev_cold)
        || (cur_cold.snap_layer != 0 && !rt.paint.pixel_snap.layer_steady(cur_cold.snap_layer))
        || inh_keys(cur, cur_cold, cur_cold.is_default_sans_clip_spill(), cc)
            != inh_keys(prev, prev_cold, prev_cold.is_default_sans_clip_spill(), pc)
    {
        return false;
    }
    if rt.tree.has_sticky {
        let (Some(csf), Some(psf)) = (rt.scroll.sticky_frame.get(i), k.sticky_frame.get(o)) else {
            return false;
        };
        if !f32_slice_bits_eq(csf, psf) {
            return false;
        }
    }
    true
}

#[inline]
fn has_layer_or_effect_inst(slice: &[Instance]) -> bool {
    slice.iter().any(|inst| {
        matches!(
            inst.kind(),
            Some(
                crate::render::Kind::Layer
                    | crate::render::Kind::LayerEnd
                    | crate::render::Kind::Effect
                    | crate::render::Kind::BackdropBlur
            )
        )
    })
}

#[cfg(debug_assertions)]
fn debug_assert_certified_slice(
    label: &str,
    live: &[Instance],
    prev: &[Instance],
    start: usize,
    end: usize,
    expect_layers_flag: Option<bool>,
) {
    debug_assert!(
        crate::render::upload::same(&live[start..end], &prev[start..end]),
        "RuntimeCore certified upload {label} [{start}..{end}) differed from PaintKeep::instances"
    );
    let (mut depth, mut saw_layer) = (0u32, false);
    for inst in &live[start..end] {
        match inst.kind() {
            Some(crate::render::Kind::Layer) => {
                depth += 1;
                saw_layer = true;
            }
            Some(crate::render::Kind::LayerEnd) => {
                depth = depth.checked_sub(1).unwrap_or_else(|| {
                    panic!(
                        "RuntimeCore certified upload {label} [{start}..{end}) unbalanced LayerEnd"
                    )
                });
            }
            Some(crate::render::Kind::Effect | crate::render::Kind::BackdropBlur) => {
                panic!(
                    "RuntimeCore certified upload {label} [{start}..{end}) had Effect/BackdropBlur"
                );
            }
            _ => {}
        }
    }
    debug_assert_eq!(
        depth, 0,
        "RuntimeCore certified upload {label} [{start}..{end}) depth {depth}"
    );
    if let Some(flag) = expect_layers_flag {
        debug_assert!(
            !saw_layer || flag,
            "RuntimeCore certified upload {label} missing prefix_has_layers"
        );
    }
}

impl RuntimeCore {
    #[inline]
    fn make_upload_prefix_proof(
        &self,
        base: (u64, u64, usize),
        next_stream_gen: u64,
        edges: (usize, usize),
        prefix_has_layers: bool,
        proof_compared_instances: u64,
    ) -> crate::render::UploadPrefixProof {
        let s = self.env.scale;
        #[cfg(debug_assertions)]
        let strict_verify = self.paint.keep.strict_check;
        #[cfg(not(debug_assertions))]
        let strict_verify = false;
        crate::render::UploadPrefixProof {
            base_paint: base.0,
            base_stream_gen: base.1,
            base_len: base.2,
            next_stream_gen,
            prefix_len: edges.0,
            suffix_len: edges.1,
            prefix_has_layers,
            scale_bits: s.to_bits(),
            paint_vp_bits: [
                (self.viewport.0 * s).to_bits(),
                (self.viewport.1 * s).to_bits(),
            ],
            text_emit_key: self.text.emit_key(),
            proof_compared_instances,
            strict_verify,
        }
    }

    #[inline]
    fn cert_frame_preconditions(&self) -> bool {
        !self.paint.is_snapshot()
            && self.motion.flying.is_empty()
            && self.motion.flights().is_empty()
            && self.paint.paint_rank.is_none()
            && !self.paint.has_active_retained_layers()
            && !self.paint.has_busy_retained_layers()
            && self.paint.eligible_retained_capture_count() == 0
            && self.surfaces.is_empty()
            && !self.paint.fast.had_any_surface
            && !self.paint.has_compositor_markers
            && !self.paint.keep.has_marks
            && crate::app_drag::peek_global().is_none()
    }

    #[inline]
    fn first_paint_child(
        &self,
        tree_order: bool,
        parent: Option<usize>,
        n: usize,
    ) -> Option<usize> {
        if tree_order {
            let fc = parent.map_or(self.paint.order_first[0], |p| self.paint.order_first[p + 1]);
            (fc != NONE).then_some(fc as usize)
        } else {
            match parent {
                None => (n > 0).then_some(0),
                Some(p) => {
                    let end = self.paint.keep.recs[p].end as usize;
                    (end > p + 1 && end <= n).then_some(p + 1)
                }
            }
        }
    }

    #[inline]
    fn next_paint_sibling(
        &self,
        tree_order: bool,
        cur: usize,
        end: usize,
        parent_end: usize,
    ) -> Option<usize> {
        if tree_order {
            let s = self.paint.order_next[cur];
            (s != NONE).then_some(s as usize)
        } else {
            (end > cur && end < parent_end).then_some(end)
        }
    }

    /// Captures the pre-swap baseline stream identity right before [`Self::keep_swap`] swaps
    /// `self.instances` into `PaintKeep::instances` and advances `cycles.paint`.
    #[inline]
    pub(in crate::runtime) fn begin_upload_prefix_frame(&mut self) {
        let (prev_paint, cur_len) = (self.paint_count(), self.instances.len());
        let t = &mut self.paint.fast.upload_prefix;
        t.prev_paint = prev_paint;
        t.prev_stream_gen = if t.active_stream_gen != 0 && t.active_len == cur_len {
            t.active_stream_gen
        } else {
            0
        };
        t.prev_len = cur_len;
        t.prev_loop_dirty_min = t.loop_dirty_min_inst;
        t.prev_loop_dirty_max_end = t.loop_dirty_max_end;
        t.loop_dirty_min_inst = usize::MAX;
        t.loop_dirty_max_end = 0;
        t.active_stream_gen = 0;
        t.active_len = 0;
        t.hold_build_frame = None;
        t.last_proof = None;
        #[cfg(debug_assertions)]
        {
            t.check_mismatches_before = self.paint.keep.check_mismatches;
            t.verify_mismatches_before = self.paint.keep.verify_mismatches;
        }
    }

    /// Assigns a fresh stream generation to the completed `self.instances` buffer and computes a
    /// certified same-offset unchanged prefix/suffix proof when all `PaintKeep` invariants hold.
    pub(in crate::runtime) fn finish_upload_prefix_frame(&mut self) {
        if self.paint.is_snapshot() {
            self.paint.fast.upload_prefix.invalidate();
            return;
        }
        let next_gen = self.paint.fast.upload_prefix.alloc_stream_gen();
        let (prefix_len, suffix_len, compared, prefix_has_layers) =
            self.compute_certified_upload_prefix();
        let hold_frame = (self.paint.passive_shape_mode == crate::el::PassiveShapeMode::Hold
            && self.has_dirty_passive_shape())
        .then_some(self.paint.keep.frame);
        let base = if prefix_len > 0 || suffix_len > 0 {
            let t = &self.paint.fast.upload_prefix;
            (t.prev_paint, t.prev_stream_gen, t.prev_len)
        } else {
            (0, 0, 0)
        };
        let proof = self.make_upload_prefix_proof(
            base,
            next_gen,
            (prefix_len, suffix_len),
            prefix_has_layers,
            compared,
        );
        let t = &mut self.paint.fast.upload_prefix;
        t.active_stream_gen = next_gen;
        t.active_len = self.instances.len();
        t.hold_build_frame = hold_frame;
        t.last_proof = Some(proof);
    }

    /// Syncs retained-layer base instances and updates `UploadPrefixTracker` after a loop-only
    /// step (`loop_step` or web `paint_cycle_tick`) without zeroing `active_stream_gen`.
    pub(in crate::runtime::paint) fn sync_loop_step_upload_prefix(
        &mut self,
        patched: &[u32],
        spliced_pre: Option<(u64, usize)>,
    ) {
        let mut sync_failed = false;
        if let Some(bridge) = self.paint.present.as_deref_mut()
            && bridge.has_active_layers()
            && !bridge.sync_base_instances_from_composited(&self.instances, patched)
        {
            self.paint.keep.off_once = true;
            sync_failed = true;
        }
        if sync_failed {
            self.paint.fast.invalidate_upload_prefix();
        } else if let Some((pre_paint, pre_len)) = spliced_pre {
            let (lo, hi) = patched
                .iter()
                .fold((self.instances.len(), 0usize), |(a, b), &s| {
                    (a.min(s as usize), b.max(s as usize + 1))
                });
            self.finish_upload_prefix_splice((pre_paint, pre_len), (lo, hi), false, true, false);
        } else {
            self.note_upload_prefix_loop_patch(patched);
        }
    }

    /// Synchronizes `UploadPrefixTracker` across an in-place `loop_step` mutation by advancing
    /// `active_stream_gen` in the shared bit-63 patched namespace and clamping the next `build()`
    /// proof to exclude every mutated slot.
    pub(in crate::runtime) fn note_upload_prefix_loop_patch(&mut self, patched: &[u32]) {
        let cur_len = self.instances.len();
        if patched.is_empty() {
            let t = &self.paint.fast.upload_prefix;
            if !self.paint.is_snapshot() && t.active_stream_gen != 0 && t.active_len == cur_len {
                let active_gen = t.active_stream_gen;
                let paint = self.paint_count();
                let proof = self.make_upload_prefix_proof(
                    (paint, active_gen, cur_len),
                    active_gen,
                    (0, 0),
                    false,
                    0,
                );
                let t = &mut self.paint.fast.upload_prefix;
                t.hold_build_frame = None;
                t.last_proof = Some(proof);
            } else {
                self.paint.fast.upload_prefix.hold_build_frame = None;
            }
            return;
        }
        let t = &self.paint.fast.upload_prefix;
        if self.paint.is_snapshot() || t.active_stream_gen == 0 || t.active_len != cur_len {
            self.paint.fast.upload_prefix.invalidate();
            return;
        }
        let (min_slot, max_end) = patched
            .iter()
            .fold((usize::MAX, 0usize), |(lo, hi), &slot| {
                (lo.min(slot as usize), hi.max(slot as usize + 1))
            });
        let (base_paint, base_gen) = (self.paint_count(), t.active_stream_gen);
        let next_gen = crate::render::upload::prefix::next_patched_stream_gen();
        let proof = self.make_upload_prefix_proof(
            (base_paint, base_gen, cur_len),
            next_gen,
            (0, 0),
            false,
            0,
        );
        let t = &mut self.paint.fast.upload_prefix;
        (t.prev_paint, t.prev_stream_gen, t.prev_len) = (base_paint, base_gen, cur_len);
        (t.active_stream_gen, t.active_len, t.hold_build_frame) = (next_gen, cur_len, None);
        t.loop_dirty_min_inst = t.loop_dirty_min_inst.min(min_slot);
        t.loop_dirty_max_end = t.loop_dirty_max_end.max(max_end);
        t.last_proof = Some(proof);
    }

    /// Synchronizes `UploadPrefixTracker` after an in-place shape splice (`try_splice_active_shapes`
    /// or `try_splice_dirty_versioned_shapes`), emitting a certified `[0..prefix_len)` (and
    /// optional trailing `suffix_len` when `!any_delta`) proof instead of `NoCandidate`.
    pub(in crate::runtime::paint) fn finish_upload_prefix_splice(
        &mut self,
        pre: (u64, usize),
        dirty: (usize, usize),
        any_delta: bool,
        check_enclosing_layers: bool,
        allow_promote_hold: bool,
    ) {
        if self.paint.is_snapshot() {
            self.paint.fast.upload_prefix.invalidate();
            return;
        }
        let (pre_paint, pre_len) = pre;
        let (mut dirty_min, mut dirty_max_end) = dirty;
        let cur_len = self.instances.len();
        if check_enclosing_layers {
            if dirty_min < cur_len
                && let Some((lo, _)) = self.enclosing_layer_bounds_for_instance(dirty_min)
            {
                dirty_min = dirty_min.min(lo);
            }
            if !any_delta
                && dirty_max_end > 0
                && dirty_max_end <= cur_len
                && let Some((_, hi)) = self.enclosing_layer_bounds_for_instance(dirty_max_end - 1)
            {
                dirty_max_end = dirty_max_end.max(hi);
            }
        }
        let t = &self.paint.fast.upload_prefix;
        let promoting_hold = allow_promote_hold
            && t.hold_build_frame == Some(self.paint.keep.frame)
            && t.active_stream_gen != 0
            && t.active_len == pre_len;
        let (base, p_cap, s_cap) = if promoting_hold && let Some(hold) = t.last_proof {
            let s_cap = if any_delta || cur_len != hold.base_len {
                0
            } else {
                hold.suffix_len
            };
            (
                (hold.base_paint, hold.base_stream_gen, hold.base_len),
                hold.prefix_len,
                s_cap,
            )
        } else if t.active_stream_gen != 0 && t.active_len == pre_len {
            let s_cap = if any_delta || cur_len != pre_len {
                0
            } else {
                cur_len
            };
            (
                (pre_paint, t.active_stream_gen, pre_len),
                pre_len.min(cur_len),
                s_cap,
            )
        } else {
            ((0, 0, 0), 0, 0)
        };

        let k = &self.paint.keep;
        let (mut prefix_len, mut suffix_len) = (0usize, 0usize);
        if base.1 != 0 && self.cert_frame_preconditions() {
            let pass0_end = k.recs.first().map_or(0, |r| r.inst[1] as usize);
            let (mut custom_limit, mut custom_suffix_floor) =
                self.custom_layer_draw_bounds(cur_len.min(base.2));
            let mut raw_prefix = dirty_min.min(p_cap);
            if k.has_lifted && raw_prefix > pass0_end {
                raw_prefix = pass0_end;
            }
            if custom_limit < raw_prefix {
                if let Some((lo, _)) = self.enclosing_layer_bounds_for_instance(custom_limit) {
                    custom_limit = custom_limit.min(lo);
                } else if k.has_lifted {
                    custom_limit = custom_limit.min(pass0_end);
                }
            }
            prefix_len = raw_prefix.min(custom_limit);
            if !any_delta && cur_len == base.2 && s_cap > 0 {
                if custom_suffix_floor > 0 {
                    if let Some((_, hi)) =
                        self.enclosing_layer_bounds_for_instance(custom_suffix_floor - 1)
                    {
                        custom_suffix_floor = custom_suffix_floor.max(hi);
                    } else if k.has_lifted {
                        custom_suffix_floor = cur_len;
                    }
                }
                let mut suffix_floor = prefix_len.max(custom_suffix_floor).max(dirty_max_end);
                if k.has_lifted && dirty_max_end > pass0_end {
                    suffix_floor = cur_len;
                }
                suffix_len = cur_len.saturating_sub(suffix_floor).min(s_cap);
            }
        }
        let prefix_has_layers = prefix_len > 0
            && (k.has_lifted
                || k.shift
                    .first()
                    .is_none_or(|sr| (sr.flags & shift::HAS_LAYER) != 0)
                || k.recs
                    .first()
                    .is_none_or(|r| r.end as usize != self.tree.nodes.len()));
        let next_gen = self.paint.fast.upload_prefix.alloc_stream_gen();
        let proof_base = if prefix_len > 0 || suffix_len > 0 {
            base
        } else {
            (0, 0, 0)
        };
        let proof = self.make_upload_prefix_proof(
            proof_base,
            next_gen,
            (prefix_len, suffix_len),
            prefix_has_layers,
            0,
        );
        let t = &mut self.paint.fast.upload_prefix;
        (t.active_stream_gen, t.active_len, t.hold_build_frame) = (next_gen, cur_len, None);
        t.loop_dirty_min_inst = t.loop_dirty_min_inst.min(dirty_min);
        t.loop_dirty_max_end = t.loop_dirty_max_end.max(dirty_max_end);
        t.last_proof = Some(proof);
    }

    /// Widens `(abs_start, abs_end)` around any ancestor (or self) opening a `KIND_LAYER` scope.
    pub(in crate::runtime::paint) fn outer_layer_bounds_for_node(
        &self,
        node_idx: usize,
        abs_start: usize,
        abs_end: usize,
    ) -> (usize, usize) {
        let (mut lo, mut hi) = (abs_start, abs_end);
        let k = &self.paint.keep;
        let mut cur = Some(node_idx);
        while let Some(idx) = cur {
            if let (Some(rec), Some(sr)) = (k.recs.get(idx), k.shift.get(idx))
                && (sr.flags & shift::SELF_LAYER) != 0
            {
                lo = lo.min(rec.inst[0] as usize);
                hi = hi.max(rec.inst[1] as usize);
            }
            cur = self.tree.nodes.get(idx).and_then(|n| n.parent());
        }
        (lo, hi)
    }

    /// Returns the certified [`crate::render::UploadPrefixProof`] for the current `self.instances`
    /// stream, including synchronized bit-63 patched proofs for `looped == true` frames.
    #[inline]
    pub(crate) fn upload_prefix_proof(
        &self,
        looped: bool,
    ) -> Option<crate::render::UploadPrefixProof> {
        let t = &self.paint.fast.upload_prefix;
        if t.active_stream_gen == 0 || t.active_len != self.instances.len() {
            return None;
        }
        t.last_proof.filter(|p| {
            p.next_stream_gen == t.active_stream_gen
                && (!looped || (p.next_stream_gen & (1u64 << 63)) != 0)
        })
    }

    fn custom_layer_draw_bounds(&self, max_inst: usize) -> (usize, usize) {
        let (mut limit, mut floor) = (max_inst, 0usize);
        let mut note = |idx: u32| {
            let i = idx as usize;
            limit = limit.min(i);
            floor = floor.max(i + 1);
        };
        for d in &self.paint.element_shaders {
            note(d.layer_instance);
        }
        for d in &self.paint.layer_masks {
            note(d.layer_instance);
        }
        for d in &self.paint.layer_motion_blurs {
            note(d.layer_instance);
        }
        for d in &self.paint.layer_scroll_fade_blurs {
            note(d.layer_instance);
        }
        for d in &self.paint.layer_drop_shadows {
            note(d.layer_instance);
        }
        for d in &self.paint.backdrop_filters {
            note(d.instance);
        }
        (limit, floor)
    }

    fn enclosing_layer_bounds_for_instance(&self, inst_idx: usize) -> Option<(usize, usize)> {
        let n = self.tree.nodes.len();
        let k = &self.paint.keep;
        let tree_order = self.paint.fast.last_build_tree_order;
        if n == 0
            || k.recs.len() != n
            || k.shift.len() != n
            || (tree_order
                && (self.paint.order_first.len() != n + 1 || self.paint.order_next.len() != n))
        {
            return Some((0, self.instances.len()));
        }
        let mut cur = self.first_paint_child(tree_order, None, n)?;
        loop {
            let rec = k.recs[cur];
            if (rec.inst[0] as usize) <= inst_idx && inst_idx < (rec.inst[1] as usize) {
                break;
            }
            cur = self.next_paint_sibling(tree_order, cur, rec.end as usize, n)?;
        }
        for _ in 0..n {
            let rec = k.recs[cur];
            if (k.shift[cur].flags & shift::SELF_LAYER) != 0 {
                return Some((rec.inst[0] as usize, rec.inst[1] as usize));
            }
            let parent_end = rec.end as usize;
            let mut child = self.first_paint_child(tree_order, Some(cur), n);
            let mut next_cur = None;
            while let Some(c) = child {
                let crec = k.recs[c];
                if (crec.inst[0] as usize) <= inst_idx && inst_idx < (crec.inst[1] as usize) {
                    next_cur = Some(c);
                    break;
                }
                child = self.next_paint_sibling(tree_order, c, crec.end as usize, parent_end);
            }
            cur = next_cur?;
        }
        Some((0, self.instances.len()))
    }

    fn compute_certified_upload_prefix(&self) -> (usize, usize, u64, bool) {
        let t = &self.paint.fast.upload_prefix;
        let k = &self.paint.keep;
        let tree_order = self.paint.fast.last_build_tree_order;
        if t.prev_stream_gen == 0
            || !k.on
            || !k.recording
            || k.off_once
            || k.instances.len() != t.prev_len
            || !self.cert_frame_preconditions()
        {
            return (0, 0, 0, false);
        }
        #[cfg(debug_assertions)]
        if k.check_mismatches != t.check_mismatches_before
            || k.verify_mismatches != t.verify_mismatches_before
        {
            return (0, 0, 0, false);
        }

        let n = self.tree.nodes.len();
        if n == 0
            || k.recs.len() != n
            || k.shift.len() != n
            || k.old.len() != n
            || k.scan_flags.len() != n
            || (tree_order
                && (self.paint.layer_paint_order().len() != n
                    || self.paint.order_first.len() != n + 1
                    || self.paint.order_next.len() != n))
        {
            return (0, 0, 0, false);
        }

        let (custom_limit_raw, custom_suffix_floor) =
            self.custom_layer_draw_bounds(self.instances.len().min(k.instances.len()));
        let custom_limit = custom_limit_raw.min(t.prev_loop_dirty_min);
        let is_lifted_root = |idx: usize| -> bool {
            self.tree.nodes[idx].vis_flags.raise()
                || (tree_order && self.paint.is_lifted_anchor(idx))
        };

        let (mut frontier, mut proof_compared, mut prefix_has_layers) = (0usize, 0u64, false);
        let mut cur = self.first_paint_child(tree_order, None, n);
        let mut steps = 0usize;

        while let Some(i) = cur {
            if steps >= n || frontier >= custom_limit {
                break;
            }
            steps += 1;
            if (self.tree.has_above && self.tree.nodes[i].above.is_some())
                || (k.has_lifted && is_lifted_root(i))
            {
                break;
            }
            let o_raw = k.old[i];
            if o_raw == NONE {
                break;
            }
            let o = o_raw as usize;
            let (Some(&was), Some(&was_shift)) = (k.prev.get(o), k.prev_shift.get(o)) else {
                break;
            };
            let (now, now_shift) = (k.recs[i], k.shift[i]);
            if now.inst[0] as usize != frontier || was.inst[0] as usize != frontier {
                break;
            }
            if let Some(p) = self.tree.nodes[i].parent() {
                let po = k.old[p];
                if po == NONE || !exported_inh_exact_eq(self, p, po as usize) {
                    break;
                }
            }
            let (end, was_end) = (now.end as usize, was.end as usize);
            if end <= i || end > n || was_end <= o || was_end > k.prev.len() {
                break;
            }

            if self.subtree_is_unshifted_keep_copy(i, o_raw, custom_limit) {
                if (now_shift.flags & shift::HAS_LAYER) != 0 {
                    prefix_has_layers = true;
                }
                frontier = now.inst[1] as usize;
                cur = if tree_order {
                    let mut u = i;
                    loop {
                        let sib = self.paint.order_next[u];
                        if sib != NONE {
                            break Some(sib as usize);
                        }
                        let Some(parent) = self.tree.nodes[u].parent() else {
                            break None;
                        };
                        let po = k.old[parent];
                        if po == NONE
                            || k.recs[parent].inst[1] as usize != frontier
                            || k.prev
                                .get(po as usize)
                                .is_none_or(|pr| pr.inst[1] as usize != frontier)
                        {
                            break None;
                        }
                        u = parent;
                    }
                } else {
                    (end < n).then_some(end)
                };
                continue;
            }

            let Some(fc) = self.first_paint_child(tree_order, Some(i), n) else {
                break;
            };
            if k.has_lifted && is_lifted_root(fc) {
                break;
            }
            let co_raw = k.old[fc];
            if co_raw == NONE {
                break;
            }
            let co = co_raw as usize;
            let Some(&was_child) = k.prev.get(co) else {
                break;
            };
            if was_child.up == 0
                || co < was_child.up as usize
                || co - was_child.up as usize != o
                || k.recs[fc].end as usize <= fc
                || (now_shift.flags & shift::SELF_LAYER) != 0
                || (was_shift.flags & shift::SELF_LAYER) != 0
                || !exported_inh_exact_eq(self, i, o)
            {
                break;
            }
            let (child_inst0, was_child_inst0) =
                (k.recs[fc].inst[0] as usize, was_child.inst[0] as usize);
            if child_inst0 != was_child_inst0
                || child_inst0 < frontier
                || child_inst0 > custom_limit
            {
                break;
            }
            let own_len = child_inst0 - frontier;
            if own_len > MAX_ANCESTOR_BOX_INSTANCES {
                break;
            }
            if own_len > 0 {
                let (cur_own, prev_own) = (
                    &self.instances[frontier..child_inst0],
                    &k.instances[frontier..child_inst0],
                );
                if has_layer_or_effect_inst(cur_own) || has_layer_or_effect_inst(prev_own) {
                    break;
                }
                proof_compared += own_len as u64;
                if !crate::render::upload::same(cur_own, prev_own) {
                    break;
                }
            }
            frontier = child_inst0;
            cur = Some(fc);
        }

        let suffix_floor = frontier
            .max(custom_suffix_floor)
            .max(t.prev_loop_dirty_max_end);
        let suffix_len = self.compute_certified_upload_suffix(n, tree_order, suffix_floor);

        #[cfg(debug_assertions)]
        {
            if frontier > 0 {
                debug_assert_certified_slice(
                    "prefix",
                    &self.instances,
                    &k.instances,
                    0,
                    frontier,
                    Some(prefix_has_layers),
                );
            }
            if suffix_len > 0 {
                let total = self.instances.len();
                debug_assert_eq!(total, k.instances.len());
                debug_assert!(frontier + suffix_len <= total);
                debug_assert_certified_slice(
                    "suffix",
                    &self.instances,
                    &k.instances,
                    total - suffix_len,
                    total,
                    None,
                );
            }
        }

        (frontier, suffix_len, proof_compared, prefix_has_layers)
    }

    fn compute_certified_upload_suffix(
        &self,
        n: usize,
        tree_order: bool,
        suffix_floor: usize,
    ) -> usize {
        let k = &self.paint.keep;
        let total_len = self.instances.len();
        if k.has_lifted || total_len != k.instances.len() || suffix_floor >= total_len {
            return 0;
        }
        let mut suffix_frontier = total_len;
        let mut parent: Option<usize> = None;

        for _ in 0..n {
            if suffix_frontier <= suffix_floor {
                break;
            }
            let parent_end = parent.map_or(n, |p| k.recs[p].end as usize);
            let mut child = self.first_paint_child(tree_order, parent, n);
            let (mut last_dirty, mut tail_ok_start, mut tail_ok_end, mut sib_steps) =
                (None, None, 0usize, 0usize);

            while let Some(c) = child {
                if sib_steps >= n {
                    return total_len - suffix_frontier;
                }
                sib_steps += 1;
                let now = k.recs[c];
                let end = now.end as usize;
                let next_child = self.next_paint_sibling(tree_order, c, end, parent_end);
                let clean = !(self.tree.has_above && self.tree.nodes[c].above.is_some())
                    && end > c
                    && end <= n
                    && (now.inst[0] as usize) >= suffix_floor
                    && (now.inst[1] as usize) <= suffix_frontier
                    && tail_ok_start.is_none_or(|_| (now.inst[0] as usize) == tail_ok_end)
                    && k.old[c] != NONE
                    && self.subtree_is_unshifted_keep_copy(c, k.old[c], suffix_frontier);
                if clean {
                    if tail_ok_start.is_none() {
                        tail_ok_start = Some(now.inst[0] as usize);
                    }
                    tail_ok_end = now.inst[1] as usize;
                } else {
                    (last_dirty, tail_ok_start, tail_ok_end) = (Some(c), None, 0);
                }
                child = next_child;
            }

            if let Some(ts) = tail_ok_start {
                if tail_ok_end != suffix_frontier {
                    break;
                }
                suffix_frontier = ts;
            }
            let Some(d) = last_dirty else {
                break;
            };
            if suffix_frontier <= suffix_floor
                || (self.tree.has_above && self.tree.nodes[d].above.is_some())
            {
                break;
            }
            let do_raw = k.old[d];
            if do_raw == NONE {
                break;
            }
            let do_idx = do_raw as usize;
            let (Some(&was_d), Some(&was_d_shift)) = (k.prev.get(do_idx), k.prev_shift.get(do_idx))
            else {
                break;
            };
            if (k.recs[d].inst[1] as usize) != suffix_frontier
                || (was_d.inst[1] as usize) != suffix_frontier
                || (k.shift[d].flags & shift::SELF_LAYER) != 0
                || (was_d_shift.flags & shift::SELF_LAYER) != 0
                || !exported_inh_exact_eq(self, d, do_idx)
            {
                break;
            }
            parent = Some(d);
        }

        total_len - suffix_frontier
    }

    fn subtree_is_unshifted_keep_copy(&self, i: usize, o_raw: u32, max_inst: usize) -> bool {
        let k = &self.paint.keep;
        let o = o_raw as usize;
        let (Some(&was), Some(&was_shift)) = (k.prev.get(o), k.prev_shift.get(o)) else {
            return false;
        };
        let (now, now_shift) = (k.recs[i], k.shift[i]);
        let (end, was_end) = (now.end as usize, was.end as usize);
        if end <= i
            || end > self.tree.nodes.len()
            || was_end <= o
            || was_end > k.prev.len()
            || end - i != was_end - o
            || !k.scan_flag(i, SCAN_CLEAN)
            || (k.has_lifted && k.scan_flag(i, SCAN_LIFTED_EXCL))
            || !now.keep
            || !was.keep
            || now.capture_slot != 0
            || was.capture_slot != 0
            || now.id != was.id
            || now.epoch != was.epoch
            || now.own != was.own
            || now.inh != was.inh
            || now.inst != was.inst
            || now.inst[1] < now.inst[0]
            || (now.inst[1] as usize) > max_inst
            || (now_shift.flags & shift::HAS_LAYER) != (was_shift.flags & shift::HAS_LAYER)
            || (now_shift.flags & shift::HAS_OUTLINE_GLYPH)
                != (was_shift.flags & shift::HAS_OUTLINE_GLYPH)
            || now_shift.inh_base != was_shift.inh_base
            || !f32_slice_bits_eq(&now_shift.origin, &was_shift.origin)
        {
            return false;
        }
        if (was_shift.flags & shift::HAS_OUTLINE_GLYPH) != 0 {
            let pcold = self.tree.nodes[i].parent().map_or(&InhCold::DEFAULT, |p| {
                self.paint.inh_cold_of(&self.paint.inh_scratch[p])
            });
            if !(pcold.rigid_gliding[0] || pcold.rigid_gliding[1]) || pcold.rigid_corr != [0.0; 2] {
                return false;
            }
        }
        #[cfg(debug_assertions)]
        let copied_ok = if k.force_copy {
            now.kept_copy()
        } else {
            k.verify.get(i).copied() == Some(o_raw)
                && k.verify_shift.get(i).copied().flatten().is_none()
        };
        #[cfg(not(debug_assertions))]
        let copied_ok = {
            let _ = o_raw;
            now.kept_copy()
        };
        if !copied_ok {
            return false;
        }

        let (now_pr, was_pr) = (now.pages(&k.rec_extras), was.pages(&k.prev_rec_extras));
        if k.pages.get(now_pr[0] as usize..now_pr[1] as usize)
            != k.prev_pages.get(was_pr[0] as usize..was_pr[1] as usize)
        {
            return false;
        }
        let (now_ir, was_ir) = (now.images(&k.rec_extras), was.images(&k.prev_rec_extras));
        if k.images.get(now_ir[0] as usize..now_ir[1] as usize)
            != k.prev_images.get(was_ir[0] as usize..was_ir[1] as usize)
        {
            return false;
        }
        if !k.prev_dot_cycles.is_empty()
            && k.prev_dot_cycles
                .iter()
                .any(|kd| kd.node >= o && kd.node < was_end)
        {
            return false;
        }
        if !k.dot_cycles.is_empty() && k.dot_cycles.iter().any(|kd| kd.node >= i && kd.node < end) {
            return false;
        }
        true
    }
}

#[cfg(test)]
#[path = "upload_prefix_tests.rs"]
mod upload_prefix_tests;
