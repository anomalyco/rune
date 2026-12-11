//! Certified same-offset unchanged GPU instance-prefix derivation from `PaintKeep`.
//!
//! At the end of [`RuntimeCore::build`], inspects the finalized `PaintKeep` tables to certify the
//! longest leading `[0..prefix_len)` slice of `RuntimeCore::instances` whose instances are
//! guaranteed bit-for-bit identical at identical `[0..prefix_len)` offsets to the unmutated prior
//! UI stream swapped into `PaintKeep::instances`. Unshifted `keep_copy` subtrees containing
//! balanced `Kind::Layer..Kind::LayerEnd` scopes and Pass-0 prefixes ahead of `.raise()` / lifted
//! nodes or custom layer draws (`element_shaders`, `layer_masks`, `layer_motion_blurs`,
//! `layer_scroll_fade_blurs`, `backdrop_filters`) are admitted; any scroll shift (`copy_shifted`),
//! clip/opacity change, `Kind::Effect` / `Kind::BackdropBlur`, lifted/reordered node, custom layer
//! draw, active retained capture, resampled `DotCycle`, or post-build splice/loop mutation stops
//! or invalidates the proof so `Uploads` fails closed to full `diff_with_shadow`.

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
fn prev_inh_cold_of<'a>(k: &'a PaintKeep, h: &Inh) -> &'a InhCold {
    match h
        .cold
        .checked_sub(1)
        .and_then(|idx| k.inh_cold.get(idx as usize))
    {
        Some(c) => c,
        None => &InhCold::DEFAULT,
    }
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
        || !f32_slice_bits_eq(
            &[
                cur.opacity,
                cur.paint_opacity,
                cur.hit_opacity,
                cur.scale,
                cur.dx,
                cur.dy,
                cur.group,
            ],
            &[
                prev.opacity,
                prev.paint_opacity,
                prev.hit_opacity,
                prev.scale,
                prev.dx,
                prev.dy,
                prev.group,
            ],
        )
        || !f32_slice_bits_eq(&cur.rigid, &prev.rigid)
    {
        return false;
    }
    let cur_clips = rt.paint.inh_clips_of(cur);
    let prev_clips = k.prev_inh_clips_of(prev);
    if !f32_slice_bits_eq(&cur_clips.0, &prev_clips.0)
        || !f32_slice_bits_eq(&cur_clips.1, &prev_clips.1)
    {
        return false;
    }
    let cur_cold = rt.paint.inh_cold_of(cur);
    let prev_cold = prev_inh_cold_of(k, prev);
    if !cur_cold.eq_sans_clip_spill(prev_cold) {
        return false;
    }
    if cur_cold.snap_layer != 0 && !rt.paint.pixel_snap.layer_steady(cur_cold.snap_layer) {
        return false;
    }
    // Also compare bit-hashed `inh_keys` so signed-zero (`-0.0` vs `+0.0`) float fields in
    // `InhCold` match bit-for-bit.
    if inh_keys(cur, cur_cold, cur_cold.is_default_sans_clip_spill(), cur_clips)
        != inh_keys(prev, prev_cold, prev_cold.is_default_sans_clip_spill(), prev_clips)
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

impl RuntimeCore {
    /// Captures the pre-swap baseline stream identity right before [`Self::keep_swap`] swaps
    /// `self.instances` into `PaintKeep::instances` and advances `cycles.paint`.
    #[inline]
    pub(in crate::runtime) fn begin_upload_prefix_frame(&mut self) {
        let prev_paint = self.paint_count();
        let cur_len = self.instances.len();
        let tracker = &mut self.paint.fast.upload_prefix;
        tracker.prev_paint = prev_paint;
        tracker.prev_stream_gen = if tracker.active_stream_gen != 0 && tracker.active_len == cur_len
        {
            tracker.active_stream_gen
        } else {
            0
        };
        tracker.prev_len = cur_len;
        tracker.active_stream_gen = 0;
        tracker.active_len = 0;
        tracker.last_proof = None;
        #[cfg(debug_assertions)]
        {
            tracker.check_mismatches_before = self.paint.keep.check_mismatches;
            tracker.verify_mismatches_before = self.paint.keep.verify_mismatches;
        }
    }

    /// Assigns a fresh stream generation to the completed `self.instances` buffer and computes a
    /// certified same-offset unchanged `[0..prefix_len)` proof when all `PaintKeep` invariants hold.
    pub(in crate::runtime) fn finish_upload_prefix_frame(&mut self) {
        if self.paint.is_snapshot() {
            self.paint.fast.upload_prefix.invalidate();
            return;
        }
        let next_stream_gen = self.paint.fast.upload_prefix.alloc_stream_gen();
        let (prefix_len, proof_compared_instances, prefix_has_layers) =
            self.compute_certified_upload_prefix();
        let s = self.env.scale;
        let paint_vp_bits = [
            (self.viewport.0 * s).to_bits(),
            (self.viewport.1 * s).to_bits(),
        ];
        let text_emit_key = self.text.emit_key();
        #[cfg(debug_assertions)]
        let strict_verify = self.paint.keep.strict_check;
        #[cfg(not(debug_assertions))]
        let strict_verify = false;

        let tracker = &mut self.paint.fast.upload_prefix;
        let (base_paint, base_stream_gen, base_len) = if prefix_len > 0 {
            (
                tracker.prev_paint,
                tracker.prev_stream_gen,
                tracker.prev_len,
            )
        } else {
            (0, 0, 0)
        };
        tracker.active_stream_gen = next_stream_gen;
        tracker.active_len = self.instances.len();
        tracker.last_proof = Some(crate::render::UploadPrefixProof {
            base_paint,
            base_stream_gen,
            base_len,
            next_stream_gen,
            prefix_len,
            prefix_has_layers,
            scale_bits: s.to_bits(),
            paint_vp_bits,
            text_emit_key,
            proof_compared_instances,
            strict_verify,
        });
    }

    /// Returns the certified [`crate::render::UploadPrefixProof`] for the current `self.instances`
    /// stream when it has not been mutated since [`Self::finish_upload_prefix_frame`] and this is
    /// not a loop-only patched frame.
    #[inline]
    pub(crate) fn upload_prefix_proof(
        &self,
        looped: bool,
    ) -> Option<crate::render::UploadPrefixProof> {
        if looped {
            return None;
        }
        let tracker = &self.paint.fast.upload_prefix;
        if tracker.active_stream_gen == 0 || tracker.active_len != self.instances.len() {
            return None;
        }
        tracker
            .last_proof
            .filter(|p| p.next_stream_gen == tracker.active_stream_gen)
    }

    fn compute_certified_upload_prefix(&self) -> (usize, u64, bool) {
        let tracker = &self.paint.fast.upload_prefix;
        if tracker.prev_stream_gen == 0 {
            return (0, 0, false);
        }
        let k = &self.paint.keep;
        let tree_order = self.paint.fast.last_build_tree_order;
        if !k.on
            || !k.recording
            || k.off_once
            || k.instances.len() != tracker.prev_len
            || self.paint.is_snapshot()
            || !self.motion.flying.is_empty()
            || !self.motion.flights().is_empty()
            || self.paint.paint_rank.is_some()
            || self.paint.has_active_retained_layers()
            || self.paint.has_busy_retained_layers()
            || self.paint.eligible_retained_capture_count() > 0
            || !self.surfaces.is_empty()
            || self.paint.fast.had_any_surface
            || self.paint.has_compositor_markers
            || k.has_marks
            || crate::app_drag::peek_global().is_some()
        {
            return (0, 0, false);
        }
        #[cfg(debug_assertions)]
        if k.check_mismatches != tracker.check_mismatches_before
            || k.verify_mismatches != tracker.verify_mismatches_before
        {
            return (0, 0, false);
        }

        let n = self.tree.nodes.len();
        let paint_order = self.paint.layer_paint_order();
        if n == 0
            || k.recs.len() != n
            || k.shift.len() != n
            || k.old.len() != n
            || k.scan_flags.len() != n
            || (tree_order && paint_order.len() != n)
        {
            return (0, 0, false);
        }

        let max_inst = self.instances.len().min(k.instances.len());
        let mut custom_limit = max_inst;
        for d in &self.paint.element_shaders {
            custom_limit = custom_limit.min(d.layer_instance as usize);
        }
        for d in &self.paint.layer_masks {
            custom_limit = custom_limit.min(d.layer_instance as usize);
        }
        for d in &self.paint.layer_motion_blurs {
            custom_limit = custom_limit.min(d.layer_instance as usize);
        }
        for d in &self.paint.layer_scroll_fade_blurs {
            custom_limit = custom_limit.min(d.layer_instance as usize);
        }
        for d in &self.paint.layer_drop_shadows {
            custom_limit = custom_limit.min(d.layer_instance as usize);
        }
        for d in &self.paint.backdrop_filters {
            custom_limit = custom_limit.min(d.instance as usize);
        }

        let has_non_lifted_reorder =
            self.tree.has_sticky || self.tree.has_paint_order || !self.tree.exit_slots.is_empty();
        let is_lifted_root = |idx: usize| -> bool {
            self.tree.nodes[idx].vis_flags.raise()
                || (tree_order && self.paint.is_lifted_anchor(idx))
        };
        let mut frontier = 0usize;
        let mut proof_compared = 0u64;
        let mut prefix_has_layers = false;
        let mut i = 0usize;

        while i < n {
            if frontier >= custom_limit {
                break;
            }
            if self.tree.has_above && self.tree.nodes[i].above.is_some() {
                break;
            }
            if k.has_lifted && is_lifted_root(i) {
                break;
            }
            if tree_order && paint_order[i] as usize != i {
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
            let now = k.recs[i];
            let now_shift = k.shift[i];
            if now.inst[0] as usize != frontier || was.inst[0] as usize != frontier {
                break;
            }
            if let Some(p) = self.tree.nodes[i].parent() {
                let po = k.old[p];
                if po == NONE || !exported_inh_exact_eq(self, p, po as usize) {
                    break;
                }
            }

            let end = now.end as usize;
            let was_end = was.end as usize;
            if end <= i || end > n || was_end <= o || was_end > k.prev.len() {
                break;
            }

            let keep_copy_ok = self.subtree_is_unshifted_keep_copy(
                i,
                o,
                o_raw,
                end,
                was_end,
                &now,
                &was,
                &now_shift,
                &was_shift,
                custom_limit,
            ) && (!tree_order
                || !has_non_lifted_reorder
                || paint_order[i..end].iter().map(|&idx| idx as usize).eq(i..end));
            if keep_copy_ok {
                debug_assert!(!tree_order || paint_order[i..end].iter().map(|&idx| idx as usize).eq(i..end));
                if (now_shift.flags & shift::HAS_LAYER) != 0 {
                    prefix_has_layers = true;
                }
                frontier = now.inst[1] as usize;
                i = end;
                continue;
            }

            // Open ancestor container on the spine to a dirty/lifted descendant: step into its
            // first child only if its own pre-child box instances and exported `Inh` match
            // bit-for-bit and the first child is not itself lifted/reordered.
            if end <= i + 1 || was_end <= o + 1 {
                break;
            }
            if (k.has_lifted && is_lifted_root(i + 1))
                || (tree_order && paint_order[i + 1] as usize != i + 1)
            {
                break;
            }
            if k.old[i + 1] != (o + 1) as u32 {
                break;
            }
            if (now_shift.flags & shift::SELF_LAYER) != 0
                || (was_shift.flags & shift::SELF_LAYER) != 0
                || !exported_inh_exact_eq(self, i, o)
            {
                break;
            }
            let child_inst0 = k.recs[i + 1].inst[0] as usize;
            let was_child_inst0 = k.prev[o + 1].inst[0] as usize;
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
                let cur_own = &self.instances[frontier..child_inst0];
                let prev_own = &k.instances[frontier..child_inst0];
                if has_layer_or_effect_inst(cur_own) || has_layer_or_effect_inst(prev_own) {
                    break;
                }
                proof_compared += own_len as u64;
                if !crate::render::upload::same(cur_own, prev_own) {
                    break;
                }
            }
            frontier = child_inst0;
            i += 1;
        }

        #[cfg(debug_assertions)]
        if frontier > 0 {
            debug_assert!(
                crate::render::upload::same(&self.instances[..frontier], &k.instances[..frontier]),
                "RuntimeCore certified upload prefix [0..{frontier}) differed from PaintKeep::instances"
            );
            let mut depth = 0u32;
            let mut saw_layer = false;
            for inst in &self.instances[..frontier] {
                match inst.kind() {
                    Some(crate::render::Kind::Layer) => {
                        depth += 1;
                        saw_layer = true;
                    }
                    Some(crate::render::Kind::LayerEnd) => {
                        depth = depth.checked_sub(1).expect(
                            "RuntimeCore certified upload prefix contained unbalanced Kind::LayerEnd",
                        );
                    }
                    Some(crate::render::Kind::Effect | crate::render::Kind::BackdropBlur) => {
                        panic!(
                            "RuntimeCore certified upload prefix [0..{frontier}) contained Effect/BackdropBlur"
                        );
                    }
                    _ => {}
                }
            }
            debug_assert_eq!(
                depth, 0,
                "RuntimeCore certified upload prefix [0..{frontier}) ended at non-zero layer depth {depth}"
            );
            debug_assert!(
                !saw_layer || prefix_has_layers,
                "RuntimeCore certified upload prefix [0..{frontier}) had Kind::Layer without prefix_has_layers"
            );
        }

        (frontier, proof_compared, prefix_has_layers)
    }

    #[allow(clippy::too_many_arguments)]
    fn subtree_is_unshifted_keep_copy(
        &self,
        i: usize,
        o: usize,
        o_raw: u32,
        end: usize,
        was_end: usize,
        now: &PaintRec,
        was: &PaintRec,
        now_shift: &shift::ShiftRec,
        was_shift: &shift::ShiftRec,
        max_inst: usize,
    ) -> bool {
        let k = &self.paint.keep;
        if end - i != was_end - o
            || !k.scan_flag(i, SCAN_CLEAN)
            || (k.has_lifted && k.scan_flag(i, SCAN_LIFTED_EXCL))
            || !now.keep
            || !was.keep
            || now.id != was.id
            || now.epoch != was.epoch
            || now.own != was.own
            || now.inh != was.inh
            || now.inst != was.inst
            || now.inst[1] < now.inst[0]
            || (now.inst[1] as usize) > max_inst
            || (now_shift.flags & shift::HAS_LAYER) != (was_shift.flags & shift::HAS_LAYER)
            || now_shift.inh_base != was_shift.inh_base
            || !f32_slice_bits_eq(&now_shift.origin, &was_shift.origin)
        {
            return false;
        }
        #[cfg(debug_assertions)]
        if !k.force_copy
            && (k.verify.get(i).copied() != Some(o_raw)
                || k.verify_shift.get(i).copied().flatten().is_some())
        {
            return false;
        }
        #[cfg(not(debug_assertions))]
        let _ = o_raw;

        let now_ir = now.images(&k.rec_extras);
        let was_ir = was.images(&k.prev_rec_extras);
        let now_imgs = now_ir[0] as usize..now_ir[1] as usize;
        let was_imgs = was_ir[0] as usize..was_ir[1] as usize;
        if k.images.get(now_imgs) != k.prev_images.get(was_imgs) {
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
