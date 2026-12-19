//! Certified same-offset unchanged GPU instance-prefix and suffix derivation from `PaintKeep`.
//!
//! At the end of [`RuntimeCore::build`], records an `O(1)` build snapshot in
//! [`UploadPrefixTracker`] and defers the `PaintKeep` tree walk until a renderer actually queries
//! [`RuntimeCore::upload_prefix_proof`] (avoiding per-frame certification overhead on headless
//! `Runtime::frame()` runs, multi-pass builds, small scenes below [`MIN_UPLOAD_PREFIX_INSTANCES`],
//! and non-kept frames). In-place `loop_step` and `shape_with_rev` / `LiveShape` splices stay
//! synchronized with `Uploads::shadow_stamp` while clamping subsequent builds to unmutated slots.

#![forbid(unsafe_code)]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use super::*;

#[path = "upload_prefix/certify.rs"]
#[doc(hidden)] pub mod certify;
#[path = "upload_prefix/retained.rs"]
#[doc(hidden)] pub mod retained;
#[path = "upload_prefix/spans.rs"]
#[doc(hidden)] pub mod spans;
#[path = "upload_prefix/tracker.rs"]
#[doc(hidden)] pub mod tracker;

#[doc(hidden)] pub use tracker::{
    MIN_UPLOAD_PREFIX_INSTANCES, PendingBuildProof, UploadPrefixTracker,
};

impl PaintBuildUploadPrefixCoreExt for RuntimeCore {
    #[inline]
    fn make_upload_prefix_proof_with_meta(
        &self,
        base: (u64, u64, usize),
        next_stream_gen: u64,
        r: spans::CertifiedUploadRanges,
        meta: (u32, [u32; 2], u64),
    ) -> crate::render::UploadPrefixProof {
        #[cfg(debug_assertions)]
        let strict_verify = self.paint.keep.or_init().strict_check;
        #[cfg(not(debug_assertions))]
        let strict_verify = false;
        crate::render::UploadPrefixProof {
            base_paint: base.0,
            base_stream_gen: base.1,
            base_len: base.2,
            next_stream_gen,
            prefix_len: r.prefix_len,
            suffix_len: r.suffix_len,
            clean_spans: r.clean_spans,
            span_count: r.span_count,
            prefix_has_layers: r.prefix_has_layers,
            scale_bits: meta.0,
            paint_vp_bits: meta.1,
            text_emit_key: meta.2,
            proof_compared_instances: r.proof_compared,
            strict_verify,
        }
    }

    #[inline]
    fn make_upload_prefix_proof_ranges(
        &self,
        base: (u64, u64, usize),
        next_stream_gen: u64,
        ranges: spans::CertifiedUploadRanges,
    ) -> crate::render::UploadPrefixProof {
        let s = self.env.scale;
        let vp = [(self.viewport.0 * s).to_bits(), (self.viewport.1 * s).to_bits()];
        self.make_upload_prefix_proof_with_meta(
            base,
            next_stream_gen,
            ranges,
            (s.to_bits(), vp, self.text.emit_key()),
        )
    }

    #[inline]
    fn make_upload_prefix_proof(
        &self,
        base: (u64, u64, usize),
        next_stream_gen: u64,
        edges: (usize, usize),
        prefix_has_layers: bool,
        proof_compared: u64,
    ) -> crate::render::UploadPrefixProof {
        let ranges = spans::CertifiedUploadRanges {
            prefix_len: edges.0,
            suffix_len: edges.1,
            prefix_has_layers,
            proof_compared,
            ..spans::CertifiedUploadRanges::EMPTY
        };
        self.make_upload_prefix_proof_ranges(base, next_stream_gen, ranges)
    }

    #[inline]
    fn cert_frame_preconditions(&self) -> bool {
        !self.paint.is_snapshot()
            && self.motion.flying.is_empty()
            && self.motion.flights().is_empty()
            && self.paint.paint_rank.is_none()
            && !self
                .paint
                .present
                .as_deref()
                .is_some_and(crate::present::PresentBridge::has_upload_prefix_blocker)
            && !self.paint.has_manual_retained_layers()
            && !self.paint.has_compositor_markers
            && !self.paint.keep.or_init().has_marks
            && crate::app_drag::peek_global().is_none()
    }

    #[inline]
    fn upload_prefix_build_eligible(&self) -> bool {
        let Some(t) = self.paint.fast.get().map(|fast| &fast.upload_prefix) else {
            return false;
        };
        let k = self.paint.keep.or_init();
        #[cfg(debug_assertions)]
        let debug_clean = k.check_mismatches == t.check_mismatches_before
            && k.verify_mismatches == t.verify_mismatches_before;
        #[cfg(not(debug_assertions))]
        let debug_clean = true;
        let retained_mode = self.paint.has_active_retained_layers() || t.retained_prev.is_some();
        t.prev_stream_gen != 0
            && (retained_mode || k.unshifted_kept > 0)
            && self.instances.len() >= MIN_UPLOAD_PREFIX_INSTANCES
            && t.prev_len >= MIN_UPLOAD_PREFIX_INSTANCES
            && (retained_mode || k.instances.len() >= MIN_UPLOAD_PREFIX_INSTANCES)
            && k.on
            && k.recording
            && !k.off_once
            && k.instances.len() == t.prev_keep_len
            && debug_clean
            && self.cert_frame_preconditions()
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
                    let end = self.paint.keep.or_init().recs[p].end as usize;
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
    fn begin_upload_prefix_frame(&mut self) {
        let (fallback_paint, keep_len) = (self.paint_count(), self.instances.len());
        let t = &mut self.paint.fast.or_insert().upload_prefix;
        let gpu_len = t.retained_prev.map_or(keep_len, |r| r.comp_len);
        // When a second `build()` runs in the same frame before GPU upload (`uploaded_stream_gen`
        // is non-zero and still lags `active_stream_gen`), do NOT anchor `prev_stream_gen` to the
        // unsubmitted Pass #1 generation; emit `NoCandidate` cleanly instead of `StreamOrPaintMismatch`.
        let active_submitted = t.uploaded_stream_gen == 0
            || (t.active_stream_gen == t.uploaded_stream_gen && t.active_len == t.uploaded_len);
        let active_valid =
            t.active_stream_gen != 0 && t.active_len == gpu_len && active_submitted;
        t.prev_paint = if active_valid && t.active_paint != 0 { t.active_paint } else { fallback_paint };
        t.prev_stream_gen = if active_valid { t.active_stream_gen } else { 0 };
        (t.prev_len, t.prev_keep_len, t.prev_pass0_inst_end) =
            (gpu_len, keep_len, active_valid.then_some(t.active_pass0_inst_end).flatten());
        (t.active_retained_single, t.active_pass0_inst_end) = (None, None);
        (t.prev_loop_dirty_min, t.prev_loop_dirty_max_end) = (t.loop_dirty_min_inst, t.loop_dirty_max_end);
        (t.loop_dirty_min_inst, t.loop_dirty_max_end) = (usize::MAX, 0);
        (t.active_paint, t.active_stream_gen, t.active_len) = (0, 0, 0);
        (t.hold_build_frame, t.pending_build) = (None, None);
        t.last_proof.set(None);
        #[cfg(debug_assertions)]
        {
            t.check_mismatches_before = self.paint.keep.or_init().check_mismatches;
            t.verify_mismatches_before = self.paint.keep.or_init().verify_mismatches;
        }
    }

    /// Assigns a fresh stream generation to the completed `self.instances` buffer and records an
    /// `O(1)` build snapshot so prefix/suffix certification runs lazily when a renderer queries
    /// [`Self::upload_prefix_proof`].
    fn finish_upload_prefix_frame(&mut self) {
        if self.paint.is_snapshot() {
            if let Some(fast) = self.paint.fast.get_mut() {
                fast.upload_prefix.invalidate();
            }
            return;
        }
        let next_gen = self.paint.fast.or_insert().upload_prefix.alloc_stream_gen();
        let hold_frame = (self.paint.passive_shape_mode == crate::el::PassiveShapeMode::Hold
            && self.has_dirty_passive_shape())
        .then_some(self.paint.keep.or_init().frame);
        let s = self.env.scale;
        let pending = PendingBuildProof {
            paint_count: self.paint_count(),
            keep_frame: self.paint.keep.or_init().frame,
            nodes_gen: self.tree.nodes_gen(),
            scale_bits: s.to_bits(),
            paint_vp_bits: [(self.viewport.0 * s).to_bits(), (self.viewport.1 * s).to_bits()],
            text_emit_key: self.text.emit_key(),
            eligible: self.upload_prefix_build_eligible(),
        };
        let (paint_count, active_pass0) = (pending.paint_count, certify::active_pass0_inst_end(self));
        let t = &mut self.paint.fast.or_insert().upload_prefix;
        (t.active_paint, t.active_stream_gen, t.active_len, t.active_pass0_inst_end) =
            (paint_count, next_gen, self.instances.len(), active_pass0);
        t.hold_build_frame = hold_frame;
        t.pending_build = Some(pending);
        t.last_proof.set(None);
        // A same-frame `PassiveShapeMode::Hold` build with a dirty passive shape may be promoted
        // by `try_splice_dirty_versioned_shapes`, which mutates `self.instances` before calling
        // `finish_upload_prefix_splice(..., allow_promote_hold: true)`. Materialize before splice.
        if hold_frame.is_some() {
            self.ensure_pending_upload_prefix_proof();
        }
    }

    fn ensure_pending_upload_prefix_proof(&self) {
        let Some(t) = self.paint.fast.get().map(|fast| &fast.upload_prefix) else {
            return;
        };
        if t.last_proof.get().is_some()
            || t.active_stream_gen == 0
            || t.active_len != self.instances.len()
        {
            return;
        }
        let Some(pending) = t.pending_build else {
            return;
        };
        let ranges = if pending.eligible
            && pending.paint_count == self.paint_count()
            && pending.keep_frame == self.paint.keep.or_init().frame
            && pending.nodes_gen == self.tree.nodes_gen()
            && self.cert_frame_preconditions()
        {
            if self.paint.has_active_retained_layers() {
                self.compute_retained_certified_upload_prefix()
            } else if let Some(prev) = t.retained_prev {
                self.compute_retained_exit_certified_upload_prefix(prev)
            } else {
                self.compute_certified_upload_prefix()
            }
        } else {
            spans::CertifiedUploadRanges::EMPTY
        };
        let base = if ranges.has_clean_ranges() {
            (t.prev_paint, t.prev_stream_gen, t.prev_len)
        } else {
            (0, 0, 0)
        };
        let proof = self.make_upload_prefix_proof_with_meta(
            base,
            t.active_stream_gen,
            ranges,
            (pending.scale_bits, pending.paint_vp_bits, pending.text_emit_key),
        );
        t.last_proof.set(Some(proof));
    }

    /// Certifies the unchanged `[0..prev.first_z_slot)` prefix and interior clean spans across an
    /// `Eligible -> Passthrough` retained transition where the pre-slot prefix stays byte-identical.
    fn compute_retained_exit_certified_upload_prefix(
        &self,
        prev: retained::PrevRetainedUpload,
    ) -> spans::CertifiedUploadRanges {
        let Some(fast) = self.paint.fast.get() else {
            return spans::CertifiedUploadRanges::EMPTY;
        };
        let (t, k) = (&fast.upload_prefix, self.paint.keep.or_init());
        let (n, tree_order) = (self.tree.nodes.len(), fast.last_build_tree_order);
        if n == 0
            || t.prev_len != prev.comp_len
            || k.instances.len() != prev.base_len
            || k.recs.len() != n
            || k.shift.len() != n
            || k.old.len() != n
            || k.scan_flags.len() != n
            || (tree_order
                && (self.paint.layer_paint_order().len() != n
                    || self.paint.order_first.len() != n + 1
                    || self.paint.order_next.len() != n))
        {
            return spans::CertifiedUploadRanges::EMPTY;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        t.cert_scans.set(t.cert_scans.get() + 1);
        let shared_len = self.instances.len().min(t.prev_len);
        let base_cap = prev.first_z_slot.min(k.instances.len()).min(shared_len);
        let custom = self.custom_layer_draw_bounds(shared_len);
        let walk_limit = base_cap.min(custom.0).min(t.prev_loop_dirty_min);
        let (prefix_len, mut proof_compared, mut prefix_has_layers) =
            self.certify_prefix_spine(n, tree_order, walk_limit, &self.instances);
        let win_end = if k.has_lifted {
            k.recs.first().map_or(0, |r| r.inst_end(&k.rec_extras) as usize).min(walk_limit)
        } else {
            walk_limit
        };
        let (clean_spans, span_count, interior_has_layers) = self.collect_interior_clean_spans(
            n, tree_order, prefix_len, win_end, custom,
            (t.prev_loop_dirty_min, t.prev_loop_dirty_max_end), &mut proof_compared,
        );
        prefix_has_layers |= interior_has_layers;
        let ranges = spans::CertifiedUploadRanges {
            prefix_len, suffix_len: 0, clean_spans, span_count, proof_compared, prefix_has_layers,
        };
        if ranges.total_clean_instances() < MIN_UPLOAD_PREFIX_INSTANCES {
            spans::CertifiedUploadRanges { proof_compared, ..spans::CertifiedUploadRanges::EMPTY }
        } else {
            ranges
        }
    }

    /// Syncs retained-layer base instances and updates `UploadPrefixTracker` after a loop-only
    /// step (`loop_step` or web `paint_cycle_tick`) without zeroing `active_stream_gen`.
    fn sync_loop_step_upload_prefix(
        &mut self,
        patched: &[u32],
        spliced_pre: Option<(u64, usize)>,
    ) {
        let mut sync_failed = false;
        if let Some(bridge) = self.paint.present.as_deref_mut()
            && bridge.has_active_layers()
            && !Self::sync_retained_loop_patches(bridge, &self.instances, patched)
        {
            self.paint.keep.or_insert().off_once = true;
            sync_failed = true;
        }
        if sync_failed {
            if let Some(fast) = self.paint.fast.get_mut() {
                fast.invalidate_upload_prefix();
            }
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
    fn note_upload_prefix_loop_patch(&mut self, patched: &[u32]) {
        let cur_len = self.instances.len();
        if patched.is_empty() {
            let Some(t) = self.paint.fast.get().map(|fast| &fast.upload_prefix) else {
                return;
            };
            if !self.paint.is_snapshot() && t.active_stream_gen != 0 && t.active_len == cur_len {
                let active_gen = t.active_stream_gen;
                let paint = if t.active_paint != 0 { t.active_paint } else { self.paint_count() };
                let proof = self.make_upload_prefix_proof((paint, active_gen, cur_len), active_gen, (0, 0), false, 0);
                let t = &mut self.paint.fast.or_insert().upload_prefix;
                (t.hold_build_frame, t.pending_build) = (None, None);
                t.last_proof.set(Some(proof));
            } else if let Some(fast) = self.paint.fast.get_mut() {
                fast.upload_prefix.hold_build_frame = None;
            }
            return;
        }
        let Some(t) = self.paint.fast.get().map(|fast| &fast.upload_prefix) else {
            return;
        };
        if self.paint.is_snapshot() || t.active_stream_gen == 0 || t.active_len != cur_len {
            if let Some(fast) = self.paint.fast.get_mut() {
                fast.upload_prefix.invalidate();
            }
            return;
        }
        let (min_slot, max_end) = patched
            .iter()
            .fold((usize::MAX, 0usize), |(lo, hi), &slot| (lo.min(slot as usize), hi.max(slot as usize + 1)));
        let base_paint = if t.active_paint != 0 { t.active_paint } else { self.paint_count() };
        let base_gen = t.active_stream_gen;
        let next_gen = crate::render::upload::prefix::next_patched_stream_gen();
        let proof = self.make_upload_prefix_proof((base_paint, base_gen, cur_len), next_gen, (0, 0), false, 0);
        let t = &mut self.paint.fast.or_insert().upload_prefix;
        (t.prev_paint, t.prev_stream_gen, t.prev_len) = (base_paint, base_gen, cur_len);
        // Preserve `base_paint` across `LoopOnly` patches so post-`Unchanged` loops keep matching
        // the renderer's live shadow `held_paint` instead of jumping to an unsubmitted `paint_count`.
        t.active_paint = base_paint;
        (t.active_stream_gen, t.active_len, t.hold_build_frame) = (next_gen, cur_len, None);
        t.loop_dirty_min_inst = t.loop_dirty_min_inst.min(min_slot);
        t.loop_dirty_max_end = t.loop_dirty_max_end.max(max_end);
        t.pending_build = None;
        t.last_proof.set(Some(proof));
    }

    /// Synchronizes `UploadPrefixTracker` after an in-place shape splice (`try_splice_active_shapes`
    /// or `try_splice_dirty_versioned_shapes`), emitting a certified `[0..prefix_len)` (and
    /// optional trailing `suffix_len` when `!any_delta`) proof instead of `NoCandidate`.
    fn finish_upload_prefix_splice(
        &mut self,
        pre: (u64, usize),
        dirty: (usize, usize),
        any_delta: bool,
        check_enclosing_layers: bool,
        allow_promote_hold: bool,
    ) {
        if self.paint.is_snapshot() {
            if let Some(fast) = self.paint.fast.get_mut() {
                fast.upload_prefix.invalidate();
            }
            return;
        }
        let (pre_paint, pre_len) = pre;
        let (mut dirty_min, mut dirty_max_end) = dirty;
        let cur_len = self.instances.len();
        if check_enclosing_layers {
            if dirty_min < cur_len && let Some((lo, _)) = self.enclosing_layer_bounds_for_instance(dirty_min) {
                dirty_min = dirty_min.min(lo);
            }
            if !any_delta && dirty_max_end > 0 && dirty_max_end <= cur_len
                && let Some((_, hi)) = self.enclosing_layer_bounds_for_instance(dirty_max_end - 1)
            {
                dirty_max_end = dirty_max_end.max(hi);
            }
        }
        let promoting_hold = self.paint.fast.get().is_some_and(|fast| {
            let t = &fast.upload_prefix;
            allow_promote_hold
                && t.hold_build_frame == Some(self.paint.keep.or_init().frame)
                && t.active_stream_gen != 0
                && t.active_len == pre_len
        });
        if promoting_hold
            && self.paint.fast.get().is_none_or(|fast| fast.upload_prefix.last_proof.get().is_none())
        {
            self.ensure_pending_upload_prefix_proof();
        }
        let hold_proof = promoting_hold
            .then(|| self.paint.fast.get().and_then(|fast| fast.upload_prefix.last_proof.get()))
            .flatten();
        let (base, p_cap, s_cap) = if let Some(hold) = hold_proof {
            let s_cap = if any_delta || cur_len != hold.base_len { 0 } else { hold.suffix_len };
            ((hold.base_paint, hold.base_stream_gen, hold.base_len), hold.prefix_len, s_cap)
        } else if let Some(t) = self.paint.fast.get().map(|fast| &fast.upload_prefix)
            && t.active_stream_gen != 0
            && t.active_len == pre_len
            && (t.uploaded_stream_gen == 0
                || (t.active_stream_gen == t.uploaded_stream_gen
                    && t.active_len == t.uploaded_len))
        {
            let base_paint = if t.active_paint != 0 { t.active_paint } else { pre_paint };
            let s_cap = if any_delta || cur_len != pre_len { 0 } else { cur_len };
            ((base_paint, t.active_stream_gen, pre_len), pre_len.min(cur_len), s_cap)
        } else {
            ((0, 0, 0), 0, 0)
        };

        let mut ranges = if base.1 != 0 {
            let (prefix_len, suffix_len, mut prefix_has_layers) = self
                .certified_clean_prefix_suffix(base.2, (dirty_min, dirty_max_end), any_delta, (p_cap, s_cap));
            let mut clean_spans = [crate::render::upload::prefix::UploadCleanSpan::EMPTY;
                crate::render::upload::prefix::MAX_UPLOAD_CLEAN_SPANS];
            let (mut span_count, mut proof_compared) = (0u8, 0u64);
            if let Some(hold) = hold_proof {
                proof_compared = hold.proof_compared_instances;
                if cur_len >= MIN_UPLOAD_PREFIX_INSTANCES
                    && base.2 >= MIN_UPLOAD_PREFIX_INSTANCES
                    && self.cert_frame_preconditions()
                {
                    spans::salvage_hold_interior_spans(
                        hold, &self.instances, cur_len, prefix_len, suffix_len,
                        (dirty_min, dirty_max_end), any_delta,
                        &mut clean_spans, &mut span_count, &mut prefix_has_layers,
                    );
                    if hold.suffix_len > suffix_len {
                        spans::salvage_hold_suffix_spans(
                            hold, pre_len, cur_len, prefix_len, suffix_len,
                            (dirty_min, dirty_max_end), any_delta,
                            &mut clean_spans, &mut span_count, &mut prefix_has_layers,
                        );
                    }
                }
            }
            spans::CertifiedUploadRanges {
                prefix_len, suffix_len, clean_spans, span_count, proof_compared, prefix_has_layers,
            }
        } else {
            spans::CertifiedUploadRanges::EMPTY
        };
        if ranges.total_clean_instances() < MIN_UPLOAD_PREFIX_INSTANCES {
            ranges = spans::CertifiedUploadRanges {
                proof_compared: ranges.proof_compared,
                ..spans::CertifiedUploadRanges::EMPTY
            };
        }
        let next_gen = self.paint.fast.or_insert().upload_prefix.alloc_stream_gen();
        let proof_base = if ranges.has_clean_ranges() { base } else { (0, 0, 0) };
        let proof = self.make_upload_prefix_proof_ranges(proof_base, next_gen, ranges);
        let cur_paint = self.paint_count();
        let t = &mut self.paint.fast.or_insert().upload_prefix;
        t.active_paint = cur_paint;
        (t.active_stream_gen, t.active_len, t.hold_build_frame) = (next_gen, cur_len, None);
        if any_delta { t.active_pass0_inst_end = None; }
        t.loop_dirty_min_inst = t.loop_dirty_min_inst.min(dirty_min);
        t.loop_dirty_max_end = t.loop_dirty_max_end.max(dirty_max_end);
        t.pending_build = None;
        t.last_proof.set(Some(proof));
    }

    /// Synchronizes `UploadPrefixTracker` after an idle-skipped frame (`try_skip_idle_build`),
    /// either certifying the unchanged prefix/suffix around in-place quiet loop patches or
    /// emitting a zero-scan identity proof keeping `active_stream_gen` intact when nothing moved.
    fn sync_quiet_idle_upload_prefix(
        &mut self,
        patched: &[u32],
        pre: (u64, usize),
    ) {
        if !patched.is_empty() {
            self.sync_loop_step_upload_prefix(patched, Some(pre));
            return;
        }
        let cur_len = self.instances.len();
        let (active_paint, active_gen, active_len) =
            self.paint.fast.get().map_or((0, 0, 0), |fast| {
                let t = &fast.upload_prefix;
                (t.active_paint, t.active_stream_gen, t.active_len)
            });
        if self.paint.is_snapshot() || active_gen == 0 || active_len != cur_len {
            if let Some(fast) = self.paint.fast.get_mut() {
                fast.upload_prefix.hold_build_frame = None;
            }
            return;
        }
        let base_paint = if active_paint != 0 { active_paint } else { pre.0 };
        let (mut prefix_len, mut suffix_len, prefix_has_layers) =
            self.certified_clean_prefix_suffix(cur_len, (cur_len, 0), false, (cur_len, cur_len));
        if prefix_len.saturating_add(suffix_len) < MIN_UPLOAD_PREFIX_INSTANCES {
            (prefix_len, suffix_len) = (0, 0);
        }
        let proof_base = if prefix_len > 0 || suffix_len > 0 { (base_paint, active_gen, cur_len) } else { (0, 0, 0) };
        let proof = self.make_upload_prefix_proof(proof_base, active_gen, (prefix_len, suffix_len), prefix_has_layers, 0);
        let t = &mut self.paint.fast.or_insert().upload_prefix;
        (t.hold_build_frame, t.pending_build) = (None, None);
        t.last_proof.set(Some(proof));
    }

    fn certified_clean_prefix_suffix(
        &self,
        base_len: usize,
        (dirty_min, dirty_max_end): (usize, usize),
        any_delta: bool,
        (p_cap, s_cap): (usize, usize),
    ) -> (usize, usize, bool) {
        let cur_len = self.instances.len();
        let k = self.paint.keep.or_init();
        let (mut prefix_len, mut suffix_len) = (0usize, 0usize);
        if cur_len >= MIN_UPLOAD_PREFIX_INSTANCES
            && base_len >= MIN_UPLOAD_PREFIX_INSTANCES
            && self.cert_frame_preconditions()
        {
            let pass0_end = k.recs.first().map_or(0, |r| r.inst_end(&k.rec_extras) as usize);
            let (mut custom_limit, mut custom_suffix_floor) =
                self.custom_layer_draw_bounds(cur_len.min(base_len));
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
            if !any_delta && cur_len == base_len && s_cap > 0 {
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
        (prefix_len, suffix_len, prefix_has_layers)
    }

    /// Widens `(abs_start, abs_end)` around any ancestor (or self) opening a `KIND_LAYER` scope.
    fn outer_layer_bounds_for_node(
        &self,
        node_idx: usize,
        abs_start: usize,
        abs_end: usize,
    ) -> (usize, usize) {
        let (mut lo, mut hi) = (abs_start, abs_end);
        let k = self.paint.keep.or_init();
        let mut cur = Some(node_idx);
        while let Some(idx) = cur {
            if let (Some(rec), Some(sr)) = (k.recs.get(idx), k.shift.get(idx))
                && (sr.flags & shift::SELF_LAYER) != 0
            {
                let r_inst = rec.inst(&k.rec_extras);
                lo = lo.min(r_inst[0] as usize);
                hi = hi.max(r_inst[1] as usize);
            }
            cur = self.tree.nodes.get(idx).and_then(|n| n.parent());
        }
        (lo, hi)
    }

    /// Returns the baseline paint ID matching the renderer's live shadow buffer for this frame:
    /// on `LoopOnly` frames after an `Unchanged` frame restored `uploaded_paint`, returns the
    /// uploaded baseline paint ID so `write_instances` and `arm_loop_inline_damage` hit the `O(K)`
    /// `patched` fast path instead of mismatching against the unsubmitted `paint_count()`.
    #[inline]
    fn upload_baseline_paint(&self, looped: bool) -> u64 {
        if looped
            && let Some(t) = self.paint.fast.get().map(|fast| &fast.upload_prefix)
        {
            if t.uploaded_paint != 0 && t.uploaded_len == self.instances.len() {
                return t.uploaded_paint;
            }
            if t.active_paint != 0 && t.active_len == self.instances.len() {
                return t.active_paint;
            }
        }
        self.paint_count()
    }

    /// Records the `(paint, stream_gen, len)` actually handed to `Renderer::next_instances_with_prefix`
    /// so intervening `Unchanged` frames that skip GPU submission can re-anchor to the renderer's
    /// live shadow baseline instead of triggering `RejectReason::StreamOrPaintMismatch`.
    #[inline]
    fn note_upload_prefix_submitted(
        &mut self,
        paint: u64,
        proof: Option<crate::render::UploadPrefixProof>,
        len: usize,
    ) {
        if let Some(p) = proof
            && p.next_stream_gen != 0
        {
            let t = &mut self.paint.fast.or_insert().upload_prefix;
            t.uploaded_paint = paint;
            t.uploaded_stream_gen = p.next_stream_gen;
            t.uploaded_len = len;
            if t.active_stream_gen == p.next_stream_gen && t.active_len == len {
                t.active_paint = paint;
            }
        } else if let Some(fast) = self.paint.fast.get_mut() {
            let t = &mut fast.upload_prefix;
            (t.uploaded_paint, t.uploaded_stream_gen, t.uploaded_len) = (0, 0, 0);
            (t.active_paint, t.active_stream_gen, t.active_len) = (0, 0, 0);
        }
    }

    /// Re-anchors `UploadPrefixTracker` to the last frame actually submitted to `Renderer` when an
    /// `Unchanged` frame skipped GPU upload after running `build()`.
    ///
    /// Sound because `Presented::same_shown_surface` already verified that `self.instances` has the
    /// exact length and digest of the uploaded stream, so the next `build()` certifies clean spans
    /// against bit-identical `PaintKeep::instances` bytes.
    #[inline]
    fn restore_unchanged_upload_prefix(&mut self) {
        if self.paint.is_snapshot() {
            return;
        }
        let cur_len = self.instances.len();
        let Some(fast) = self.paint.fast.get_mut() else {
            return;
        };
        let t = &mut fast.upload_prefix;
        if t.active_stream_gen == 0
            || t.uploaded_stream_gen == 0
            || t.active_len != cur_len
            || t.uploaded_len != cur_len
        {
            return;
        }
        if t.active_stream_gen != t.uploaded_stream_gen || t.active_paint != t.uploaded_paint {
            (t.active_paint, t.active_stream_gen, t.active_len) =
                (t.uploaded_paint, t.uploaded_stream_gen, t.uploaded_len);
            (t.hold_build_frame, t.pending_build) = (None, None);
            t.last_proof.set(None);
        }
    }

    /// Returns the certified [`crate::render::UploadPrefixProof`] for the current `self.instances`
    /// stream, lazily materializing the proof from the latest build snapshot at most once and
    /// including synchronized bit-63 patched proofs for `looped == true` frames.
    #[inline]
    fn upload_prefix_proof(
        &self,
        looped: bool,
    ) -> Option<crate::render::UploadPrefixProof> {
        let Some(t) = self.paint.fast.get().map(|fast| &fast.upload_prefix) else {
            return None;
        };
        if t.active_stream_gen == 0 || t.active_len != self.instances.len() {
            return None;
        }
        if looped && (t.active_stream_gen & (1u64 << 63)) == 0 {
            return None;
        }
        if t.last_proof.get().is_none() {
            self.ensure_pending_upload_prefix_proof();
        }
        t.last_proof.get().filter(|p| {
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
        self.paint.element_shaders.iter().for_each(|d| note(d.layer_instance));
        self.paint.layer_masks.iter().for_each(|d| note(d.layer_instance));
        self.paint.layer_motion_blurs.iter().for_each(|d| note(d.layer_instance));
        self.paint.layer_scroll_fade_blurs.iter().for_each(|d| note(d.layer_instance));
        self.paint.layer_drop_shadows.iter().for_each(|d| note(d.layer_instance));
        self.paint.backdrop_filters.iter().for_each(|d| note(d.instance));
        self.paint.effect_backdrops.iter().for_each(|d| note(d.at));
        (limit, floor)
    }

    fn enclosing_layer_bounds_for_instance(&self, inst_idx: usize) -> Option<(usize, usize)> {
        let n = self.tree.nodes.len();
        let k = self.paint.keep.or_init();
        let tree_order = self.paint.fast.get().is_some_and(|fast| fast.last_build_tree_order);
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
            let r_inst = rec.inst(&k.rec_extras);
            if (r_inst[0] as usize) <= inst_idx && inst_idx < (r_inst[1] as usize) {
                break;
            }
            cur = self.next_paint_sibling(tree_order, cur, rec.end as usize, n)?;
        }
        for _ in 0..n {
            let rec = k.recs[cur];
            if (k.shift[cur].flags & shift::SELF_LAYER) != 0 {
                let r_inst = rec.inst(&k.rec_extras);
                return Some((r_inst[0] as usize, r_inst[1] as usize));
            }
            let parent_end = rec.end as usize;
            let mut child = self.first_paint_child(tree_order, Some(cur), n);
            let mut next_cur = None;
            while let Some(c) = child {
                let crec = k.recs[c];
                let c_inst = crec.inst(&k.rec_extras);
                if (c_inst[0] as usize) <= inst_idx && inst_idx < (c_inst[1] as usize) {
                    next_cur = Some(c);
                    break;
                }
                child = self.next_paint_sibling(tree_order, c, crec.end as usize, parent_end);
            }
            cur = next_cur?;
        }
        Some((0, self.instances.len()))
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildUploadPrefixCoreExt {
    fn make_upload_prefix_proof_with_meta(&self, base: (u64, u64, usize), next_stream_gen: u64, r: spans::CertifiedUploadRanges, meta: (u32, [u32; 2], u64)) -> crate::render::UploadPrefixProof;
    fn make_upload_prefix_proof_ranges(&self, base: (u64, u64, usize), next_stream_gen: u64, ranges: spans::CertifiedUploadRanges) -> crate::render::UploadPrefixProof;
    fn make_upload_prefix_proof(&self, base: (u64, u64, usize), next_stream_gen: u64, edges: (usize, usize), prefix_has_layers: bool, proof_compared: u64) -> crate::render::UploadPrefixProof;
    fn cert_frame_preconditions(&self) -> bool;
    fn upload_prefix_build_eligible(&self) -> bool;
    fn first_paint_child(&self, tree_order: bool, parent: Option<usize>, n: usize) -> Option<usize>;
    fn next_paint_sibling(&self, tree_order: bool, cur: usize, end: usize, parent_end: usize) -> Option<usize>;
    fn begin_upload_prefix_frame(&mut self);
    fn finish_upload_prefix_frame(&mut self);
    fn ensure_pending_upload_prefix_proof(&self);
    fn compute_retained_exit_certified_upload_prefix(&self, prev: retained::PrevRetainedUpload) -> spans::CertifiedUploadRanges;
    fn sync_loop_step_upload_prefix(&mut self, patched: &[u32], spliced_pre: Option<(u64, usize)>);
    fn note_upload_prefix_loop_patch(&mut self, patched: &[u32]);
    fn finish_upload_prefix_splice(&mut self, pre: (u64, usize), dirty: (usize, usize), any_delta: bool, check_enclosing_layers: bool, allow_promote_hold: bool);
    fn sync_quiet_idle_upload_prefix(&mut self, patched: &[u32], pre: (u64, usize));
    fn certified_clean_prefix_suffix(&self, base_len: usize, arg0: (usize, usize), any_delta: bool, arg1: (usize, usize)) -> (usize, usize, bool);
    fn outer_layer_bounds_for_node(&self, node_idx: usize, abs_start: usize, abs_end: usize) -> (usize, usize);
    fn upload_baseline_paint(&self, looped: bool) -> u64;
    fn note_upload_prefix_submitted(&mut self, paint: u64, proof: Option<crate::render::UploadPrefixProof>, len: usize);
    fn restore_unchanged_upload_prefix(&mut self);
    fn upload_prefix_proof(&self, looped: bool) -> Option<crate::render::UploadPrefixProof>;
    fn custom_layer_draw_bounds(&self, max_inst: usize) -> (usize, usize);
    fn enclosing_layer_bounds_for_instance(&self, inst_idx: usize) -> Option<(usize, usize)>;
}
