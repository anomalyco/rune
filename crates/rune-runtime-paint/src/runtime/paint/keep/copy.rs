//! Paint keep: copying a subtree from the last paint, as it was or shifted, the records
//! the next paint copies it from, and gated zero-overhead miss-reason telemetry.
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;
use crate::frame::stage::PaintKeepMissReason;

mod cold;
mod inh_remap;
mod sparse;
mod spatial_empty;
use inh_remap::{copy_and_remap_siblings_inh, copy_and_remap_subtree_inh, remap_kept_inh_range_in_place};
pub(super) use inh_remap::{parent_inh_is_identity, sync_own_inh_range};

#[cfg(debug_assertions)]
#[doc(hidden)] pub fn should_panic_on_mismatch(strict_check: bool, is_test: bool, env: Option<&str>) -> bool {
    strict_check || env == Some("1") || (is_test && env != Some("0"))
}

impl PaintKeep {
    /// Debug builds: records a self-check mismatch, writes the diagnostic to stderr, and panics
    /// when strict mode is active. Cold path: healthy debug frames never call this, and release
    /// builds compile it out.
    #[cfg(debug_assertions)] #[cold] #[inline(never)]
    #[doc(hidden)] pub fn record_mismatch(&mut self, shifted: bool, path: &str, differ: &[&str]) { cold::record_mismatch(self, shifted, path, differ); }

    /// Resets per-frame paint-keep telemetry state and latches whether `FrameObservation` is active.
    #[inline]
    #[doc(hidden)] pub fn begin_frame_telemetry(&mut self, track_reasons: bool) {
        self.track_reasons = track_reasons;
        self.frame_paint_passes = 0;
        self.frame_unshifted_hits = 0;
        self.frame_exec_path = crate::frame::stage::FrameExecPath::Unknown;
        self.reset_pass_telemetry();
    }

    /// Resets per-pass telemetry scratch before a paint pass or retry so abandoned Pass 1 retries
    /// never double-count into cumulative totals.
    #[inline]
    #[doc(hidden)] pub fn reset_pass_telemetry(&mut self) {
        self.pass_unshifted_hits = 0;
        self.pass_miss_reasons = [0; PaintKeepMissReason::COUNT];
        self.global_miss_reason = None;
    }

    /// Commits a completed paint pass's per-pass counters into the frame and cumulative snapshot
    /// (called strictly from `keep_end`, never for abandoned retry passes).
    #[inline]
    #[doc(hidden)] pub fn commit_pass_telemetry(&mut self) {
        self.frame_unshifted_hits = self
            .frame_unshifted_hits
            .saturating_add(self.pass_unshifted_hits);
        self.pass_unshifted_hits = 0;
        if self.track_reasons { cold::commit_miss_reasons(self); }
    }

    /// Always increments `shape_spliced_frames`; only writes `ShapeSplice` when no built/diagnostic path claimed the frame (post-step `repaint_dirty_versioned_shapes` runs after `finish_frame_telemetry`).
    #[inline] #[doc(hidden)] pub fn record_shape_splice(&mut self) { use crate::frame::stage::FrameExecPath as P; self.stats.shape_spliced_frames = self.stats.shape_spliced_frames.saturating_add(1); if matches!(self.frame_exec_path, P::Unknown | P::IdlePaintSkip) { self.frame_exec_path = P::ShapeSplice; } }
    #[inline] #[doc(hidden)] pub fn record_double_build_shape(&mut self) { self.stats.double_build_frames = self.stats.double_build_frames.saturating_add(1); self.frame_exec_path = crate::frame::stage::FrameExecPath::DoubleBuildShape; }
    #[inline] #[doc(hidden)] pub fn record_retained_retry(&mut self) { self.stats.retained_retry_frames = self.stats.retained_retry_frames.saturating_add(1); self.frame_exec_path = crate::frame::stage::FrameExecPath::RetainedRetry; }
    #[inline] #[doc(hidden)] pub fn record_idle_skip(&mut self) { self.stats.idle_skipped_frames = self.stats.idle_skipped_frames.saturating_add(1); self.frame_exec_path = crate::frame::stage::FrameExecPath::IdlePaintSkip; }

    #[cold] #[inline(never)] #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn record_begin_off(&mut self, n: usize, has_flights: bool, prev_key: Option<u64>, key: Option<u64>, retry_stamp_ok: bool, was_off_once: bool, recording: bool) {
        cold::record_begin_off(self, cold::BeginOffArgs { n, has_flights, prev_key, key, retry_stamp_ok, was_off_once, recording });
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn bump_pass_miss_reason(&mut self, reason: PaintKeepMissReason) {
        let idx = reason as usize;
        self.pass_miss_reasons[idx] = self.pass_miss_reasons[idx].saturating_add(1);
    }
}


impl PaintKeepCopyCoreExt for RuntimeCore {
    /// Zero-allocation O(1) cold-path classifier for a node whose `SCAN_CLEAN` bit is clear.
    #[cold] #[inline(never)] fn classify_unclean_node(&self, i: usize) -> PaintKeepMissReason { cold::classify_unclean_node(self, i) }

    #[cold] #[inline(never)] fn classify_shift_plan_miss(&self, o: usize, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), inh_base: u64) -> PaintKeepMissReason { cold::classify_shift_plan_miss(self, o, pinh, pinh_clips, inh_base) }

    #[cold] #[inline(never)] fn record_unfit_miss_cold(&mut self, i: usize) { cold::record_unfit_miss(self, i); }

    #[cold] #[inline(never)] fn record_unclean_miss_cold(&mut self, i: usize) { cold::record_unclean_miss(self, i); }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn try_keep_layout_shifted_cold(&mut self, i: usize, p0_hint: Option<(&rune_motion::Presented, Option<([f64; 2], u32)>)>, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold_buf: Option<&InhCold>, inh: u64, inh_base: u64, glyph_count: &mut usize) -> Option<Option<usize>> {
        self.try_keep_layout_shifted(i, p0_hint, pinh, pinh_clips, pcold_buf, inh, inh_base, glyph_count)
    }

    /// Node `i` inherits `pinh`: copies its subtree from the last paint when that's what it would
    /// paint, and returns how many nodes it holds.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn keep_or_paint(&mut self, i: usize, p0_hint: Option<(&rune_motion::Presented, Option<([f64; 2], u32)>)>, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold_buf: Option<&InhCold>, glyph_count: &mut usize, tree_order: bool) -> Option<usize> {
        // Only a node that can be copied (or finish this frame keepable) needs what it inherits.
        let (on, swapped_from_bank, scan_flags_i, subtree_unfit_i, track_reasons, prev_atlas_stamp) = {
            let k = self.paint.keep.or_init();
            if !k.recording || k.in_lifted || !k.recs[i].keep() {
                let track = k.track_reasons && k.recording;
                if track {
                    self.record_unfit_miss_cold(i);
                }
                return None;
            }
            (
                k.on,
                k.swapped_from_bank,
                k.scan_flags.get(i).copied().unwrap_or(0),
                k.subtree_unfit.get(i).copied().unwrap_or(false),
                k.track_reasons,
                k.atlas_stamp,
            )
        };
        let on = if on && prev_atlas_stamp != self.keep_atlas_stamp() { cold::invalidate_atlas_stamp(self.paint.keep.or_insert(), track_reasons); false } else { on };
        let clean = (scan_flags_i & SCAN_CLEAN) != 0;
        let layout_cand = !swapped_from_bank && (scan_flags_i & SCAN_LAYOUT_CAND) != 0;
        // Ancestors with a `!SCAN_FITS` descendant always lose `keep` in `keep_close` and cannot
        // be offscreen-skipped or leaf-shape-spliced, so skip hashing/interning on their miss path.
        // Cleanable dirty nodes still record `inh`/`inh_base`/`origin_id` for the next frame and
        // for `try_keep_layout_shifted_cold` / `try_skip_offscreen_subtree`.
        if (!on || !clean) && !layout_cand && subtree_unfit_i {
            if track_reasons {
                self.record_unclean_miss_cold(i);
            }
            return None;
        }
        let (inh, inh_base) = {
            let state::PaintState { keep, inh_mods, inh_cold, pixel_snap, .. } = &mut self.paint;
            let k = keep.or_insert();
            let (inh, inh_base) = scan::cached_inh_keys(&mut k.base_cache, inh_mods, inh_cold, pixel_snap.or_init(), &self.tree, self.tree.has_sticky, &self.scroll.sticky_frame, i, pinh, pinh_clips, pcold_buf);
            k.recs[i].inh = inh;
            let origin_id = shift::intern_shift_origin(&mut k.shift_origins, [pinh.dx, pinh.dy, pinh.rigid[0], pinh.rigid[1]]);
            let sr = &mut k.shift[i];
            sr.inh_base = inh_base;
            sr.origin_id = origin_id;
            (inh, inh_base)
        };
        if !on || !clean {
            if on && layout_cand && self.paint.spatial.active_rigid_sid().is_none() && self.paint.spatial.can_reuse_keep_node(i, self.paint.keep.or_init().old[i] as usize)
                && let Some(res) = self.try_keep_layout_shifted_cold(i, p0_hint, pinh, pinh_clips, pcold_buf, inh, inh_base, glyph_count)
            {
                return res;
            }
            if track_reasons {
                self.record_unclean_miss_cold(i);
            }
            return None;
        }
        self.keep_replay_clean(i, pinh, pinh_clips, pcold_buf, inh, inh_base, glyph_count, tree_order)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn keep_replay_clean(&mut self, i: usize, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold_buf: Option<&InhCold>, inh: u64, inh_base: u64, glyph_count: &mut usize, tree_order: bool) -> Option<usize> {
        let k = self.paint.keep.or_init();
        let (o, len) = (k.old[i] as usize, k.subtree_len[i] as usize);
        let dense = k.subtrees_dense_preorder(i, o, len);
        let end = i + len;
        let r = k.prev[o];
        if !r.keep() || r.subtree_len as usize != len || r.capture_slot() != 0 || (!dense && k.has_prev_dot_cycle_in_subtree(o)) || (k.swapped_from_bank && (self.paint.spatial.has_open() || self.paint.spatial.prev_had_spatial)) {
            if k.track_reasons {
                let reason = if r.capture_slot() != 0 { PaintKeepMissReason::EffectOrLayer } else if r.subtree_len as usize != len { PaintKeepMissReason::TreeChanged } else { PaintKeepMissReason::KeepDisabled };
                self.paint.keep.or_insert().bump_pass_miss_reason(reason);
            }
            return None;
        }
        // Inside a scaled layer: in-place copy requires a settled, steady, still layer; shifted
        // horizontal integer-pixel reuse is validated strictly inside `shift::plan`.
        let pcold = pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh));
        let renumbered = if self.paint.spatial.can_reuse_keep_node(i, o) {
            None
        } else {
            match cold::check_spatial_reuse(self, (i, o, end), r, inh, pcold.rounded.is_none()) {
                Ok(from) => from,
                Err(reason) => {
                    if k.track_reasons { self.paint.keep.or_insert().bump_pass_miss_reason(reason); }
                    return None;
                }
            }
        };
        let layer = pcold.snap_layer;
        let vp_changed = r.capture_slot() == 0 && (self.paint.spatial.cur_sid() == 0 || self.paint.spatial.current_is_leaf()) && k.vp_changed();
        let plan = if r.inh == inh {
            if layer != 0
                && (pinh.scale_motion != ScaleMotion::Still
                    || !self.paint.pixel_snap.or_init().layer_steady(layer))
            {
                if k.track_reasons { self.paint.keep.or_insert().bump_pass_miss_reason(PaintKeepMissReason::MotionActive); }
                return None;
            }
            if (k.prev_shift[o].flags & shift::HAS_OUTLINE_GLYPH) != 0
                && !(self.paint.spatial.cur_outline_glide() && self.text.draws_outline_glides())
                && !cold::outline_glyph_unshifted_ok(self, pinh, pcold)
            {
                if k.track_reasons { self.paint.keep.or_insert().bump_pass_miss_reason(PaintKeepMissReason::SubpixelShift); }
                return None;
            }
            if vp_changed && (!dense || !shift::vp_change_unshifted_ok(self, i, o, pinh_clips, pcold)) {
                if k.track_reasons { self.paint.keep.or_insert().bump_pass_miss_reason(PaintKeepMissReason::ClipChanged); }
                return None;
            }
            None
        } else {
            match cold::plan_shifted_replay(self, (i, o), pinh, pinh_clips, pcold, (inh, inh_base)) {
                Ok(p) => Some(p),
                Err(r) => { if let Some(r) = r { self.paint.keep.or_insert().bump_pass_miss_reason(r); } return None; }
            }
        };
        let r_imgs = r.images(&k.prev_rec_extras);
        if (r.capture_slot() != 0 || (r_imgs[1] > r_imgs[0] && plan.is_none_or(|p| p.mode == shift::ShiftMode::Visible))) && !cold::check_slot_and_images(self, (i, o, end), r, r_imgs, plan) { return None; }
        #[cfg(debug_assertions)] if !self.paint.keep.or_init().force_copy { if dense { cold::arm_debug_verify(self.paint.keep.or_insert(), i, o, end, plan); } return None; }
        let first_instance = self.instances.len();
        let copied_end = match plan {
            None => {
                if dense && renumbered.is_none() && self.can_coalesce_keep_siblings(i, o, r, inh, layer, vp_changed, tree_order) {
                    self.keep_copy_siblings(i, end, inh, glyph_count)
                } else {
                    self.keep_copy(i, o, end, glyph_count);
                    end
                }
            }
            Some(plan) => {
                shift::copy_shifted_or_siblings(self, i, o, end, plan, pinh, pcold_buf, glyph_count, tree_order)
            }
        };
        if let Some(from) = renumbered { cold::renumber_kept(self, i, copied_end, first_instance, from); }
        if dense && plan.is_none() { let k = self.paint.keep.or_insert(); k.hi = k.hi.max(copied_end); }
        Some(copied_end - i)
    }

    fn begin_kept_copy(&mut self, o: usize) -> (PaintRec, KeepBases) {
        let k = self.paint.keep.or_insert();
        k.open.pop();
        k.open_starts.pop();
        (k.prev[o], [self.instances.len(), self.hit.hits.len(), self.hit.wheel_hits.len(), self.hit.overlay_hits.len(), self.hit.help_hits.len(), self.hit.drop_hits.len(), k.pages.len(), k.images.len()])
    }

    fn finish_kept_copy(&mut self, i: usize, o: usize, len: usize, r_inst0: u32, inst_at: usize, dot_shift: Option<[f32; 2]>) {
        // Copying popped `i` from `k.open` and skipped `keep_close`, so fold its shift
        // metadata (INNER_CLIP, bounds, cull, hits, visibility) into its freshly painted parent.
        let k = self.paint.keep.or_insert();
        if let Some(p) = self.tree.node(i).parent() {
            let closed = k.recs[i];
            if !closed.keep() { k.recs[p].set_keep(false); }
            if !closed.layout_vis() { k.recs[p].set_layout_vis(false); }
            if closed.has_marker() { k.recs[p].set_has_marker(true); }
            shift::fold_into_parent_in(&self.tree, &mut k.shift, closed, i, p);
        }
        k.kept += len;
        if let Some(delta) = dot_shift { self.keep_copy_dot_cycles(i, o, len, r_inst0, inst_at, delta); }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn can_coalesce_keep_siblings(&self, i: usize, o: usize, r: PaintRec, inh: u64, layer: u32, vp_changed: bool, tree_order: bool) -> bool {
        let (k, slot, node_i, has_sticky) = (self.paint.keep.or_init(), r.capture_slot(), self.tree.node(i), self.tree.has_sticky);
        if (tree_order
            && (!k.same_layer_order
                || self.paint.layer_paint_order.len() != self.tree.live_len()
                || self.paint.layer_paint_order.get(k.cur_paint_index).copied() != Some(i as u32)))
            || !k.last_same_topo || !k.both_dense_preorder() || o != i || layer != 0 || vp_changed || inh == 0
            || (r.range_mask & (RANGE_HELP | RANGE_DROP)) != 0 || (k.prev_shift[o].flags & shift::HAS_OUTLINE_GLYPH) != 0
            || k.in_lifted || (k.scan_flags[i] & SCAN_LIFTED_EXCL) != 0
            || k.has_prev_dot_cycle_in_subtree(o)
            || k.cycles.has_open_cycle() || k.cycles.open.is_some()
            || !self.motion.flying.is_empty() || self.paint.paint_rank.is_some() || self.paint.fast.get().is_some_and(|fast| fast.snapshot.is_some())
            || slot != 0
            || node_i.sticky.is_some() || node_i.scroll.is_some()
            || (has_sticky && (self.scroll.sticky_frame.is_ancestor(i) || k.sticky_frame.raw_idx(i) == u16::MAX))
            || self.paint.row_dy_at(i) != 0.0 || self.paint.row_dy_exact_at(i) != 0.0 || self.paint.row_phase_pt_at(i) != 0.0
        { return false; }
        let Some(p) = node_i.parent().filter(|&p| self.tree.node(p).text().is_none()) else { return false };
        let parent_inh = self.paint.inh_scratch[p];
        parent_inh.cold == 0 || self.paint.inh_cold_of(&parent_inh).first_fade >= 1.0
    }

    fn remap_kept_inh_range(&mut self, i: usize, o: usize, len: usize) -> bool {
        remap_kept_inh_range_in_place(&self.tree, &mut self.paint, i, o, len)
    }

    /// Greedily extends an unshifted base-stream `same_topo` copy across immediately following
    /// contiguous clean siblings under the same parent to emit one bulk slice copy per run.
    #[inline(never)]
    fn keep_copy_siblings(&mut self, i: usize, first_end: usize, inh: u64, glyph_count: &mut usize) -> usize {
        let (n, has_sticky) = (self.tree.slot_cap(), self.tree.has_sticky);
        debug_assert!(self.paint.keep.or_init().both_dense_preorder());
        let parent = self.tree.node(i).parent().expect("checked by can_coalesce_keep_siblings");
        let (slot, first_sticky, inst_lo, mut inst_hi, mut total_glyphs, mut merged_ranges, mut end, mut sib_count, mut has_marker, mut all_kept_copy, mut any_range_mask, mut extras_span, mut extras_contig, mut own_inh_lo, mut own_inh_hi) = {
            let k = self.paint.keep.or_init();
            let r0 = k.prev[i];
            let r0_own = (k.prev_shift[i].extra_flags & shift::HAS_OWN_INH_HANDLE) != 0;
            let (mut ranges, mut rem) = ([[0u32; 2]; 7], r0.range_mask & RANGE_STD_MASK);
            while rem != 0 {
                let idx = rem.trailing_zeros() as usize;
                ranges[idx] = r0.range(&k.prev_rec_extras, 1u8 << idx);
                rem &= rem - 1;
            }
            let r0_inst = r0.inst(&k.prev_rec_extras);
            let sf = if has_sticky { k.sticky_frame.raw_idx(i) } else { 0 };
            let mut span0 = None;
            let contig0 = r0.capture_slot() == 0
                && merge_kept_extras_span(&mut span0, &k.prev[i..first_end], r0, k.prev_rec_extras.len());
            (
                r0.capture_slot(), sf, r0_inst[0], r0_inst[1], r0.glyphs(&k.prev_rec_extras) as usize,
                ranges, first_end, 1usize, r0.has_marker(), r0.kept_copy(), r0.range_mask,
                span0, contig0,
                if r0_own { i } else { usize::MAX },
                if r0_own { first_end } else { 0 },
            )
        };
        let (order_pos, has_prev_dot_cycles) = {
            let k = self.paint.keep.or_init();
            (k.cur_paint_index, !k.prev_dot_cycles.is_empty())
        };
        let tree_order = !self.paint.layer_paint_order.is_empty();
        let cur_sid = self.paint.spatial.cur_sid();
        let cull_shift_buf = (cur_sid != 0 && !self.paint.spatial.can_reuse_keep_node(i, i)).then(|| self.paint.spatial.keep_cull_shifted_rects(i, i)).flatten().map(|(pc, cc)| (cur_sid, pc, cc));
        let cull_shift = cull_shift_buf.as_ref();
        let flags = (tree_order, has_sticky, cur_sid != 0 || self.paint.spatial.prev_had_spatial, !self.paint.row_dy.is_empty(), !self.paint.row_dy_exact.is_empty(), !self.paint.row_phase_pt.is_empty(), has_prev_dot_cycles);
        debug_assert_eq!(slot, 0);
        {
            let (tree, k, spatial, sticky, scene, layer_order) = (&self.tree, self.paint.keep.or_init(), &self.paint.spatial, &self.scroll.sticky_frame, &self.scene, &self.paint.layer_paint_order);
            let row_dys = (&self.paint.row_dy[..], &self.paint.row_dy_exact[..], &self.paint.row_phase_pt[..]);
            while end < n {
                let next = end;
                let Some((r_next, sr_next, next_end, r_next_hi, cand)) = try_extend_keep_sibling(tree, k, spatial, sticky, scene, layer_order, row_dys, (i, next, parent, slot, first_sticky, inh, inst_hi, order_pos), flags, cull_shift, merged_ranges) else { break };
                let next_glyphs = r_next.glyphs(&k.prev_rec_extras) as usize;
                if extras_contig {
                    extras_contig = merge_kept_extras_span(&mut extras_span, &k.prev[next..next_end], r_next, k.prev_rec_extras.len());
                }
                if (sr_next.extra_flags & shift::HAS_OWN_INH_HANDLE) != 0 {
                    if own_inh_lo == usize::MAX { own_inh_lo = next; }
                    own_inh_hi = next_end;
                }
                (merged_ranges, inst_hi, total_glyphs, end, sib_count) = (cand, r_next_hi, total_glyphs + next_glyphs, next_end, sib_count + 1);
                has_marker |= r_next.has_marker();
                all_kept_copy &= r_next.kept_copy();
                any_range_mask |= r_next.range_mask;
            }
        }
        if sib_count == 1 { self.keep_copy(i, i, first_end, glyph_count); return first_end; }
        let (len, (_, bases)) = (end - i, self.begin_kept_copy(i));
        let (ilo, ihi) = (inst_lo as usize, inst_hi as usize);
        let mut found_marker = false;
        {
            let k = self.paint.keep.or_init();
            self.instances.extend_from_slice(&k.instances[ilo..ihi]);
            if self.track_marks { found_marker = cold::copy_kept_marks(k, &mut self.marks, bases[0], ilo, ihi, self.paint.has_compositor_markers); }
            let [hlo, hhi] = merged_ranges[0];
            if hhi > hlo {
                let range = hlo as usize..hhi as usize;
                self.hit.hits.extend_from_slice(&k.hits[range.clone()]);
                self.hit.copy_kept_packed_hits(range, k.hits.len(), bases[1], self.tree.nodes_gen(), self.commit.commit_gen(), None);
            }
            let ([wlo, whi], [olo, ohi]) = (merged_ranges[1], merged_ranges[2]);
            if whi > wlo { self.hit.wheel_hits.extend_from_slice(&k.wheel[wlo as usize..whi as usize]); }
            if ohi > olo { self.hit.overlay_hits.extend_from_slice(&k.overlay[olo as usize..ohi as usize]); }
        }
        self.hit.record_spatial_since(bases[1], bases[2], bases[3], bases[4], bases[5], self.paint.spatial.cur_sid());
        if found_marker || has_marker { self.paint.has_compositor_markers = true; }
        if merged_ranges[5][1] > merged_ranges[5][0] || merged_ranges[6][1] > merged_ranges[6][0] { cold::copy_kept_pages_and_images(self.paint.keep.or_insert(), &mut self.text, merged_ranges[5], merged_ranges[6]); }
        *glyph_count += total_glyphs;
        {
            let state::PaintState { drawn, drawn_scale, seen, spatial, keep, .. } = &mut self.paint;
            copy_kept_node_meta(drawn, drawn_scale, seen, spatial, keep.or_insert(), (i, i, len));
        }
        let need_sync_own_inh = copy_and_remap_siblings_inh(
            &self.tree, &mut self.paint, parent, i, end, own_inh_lo, own_inh_hi,
        );
        let state::PaintState { inh_scratch, keep, .. } = &mut self.paint;
        let k = keep.or_insert();
        if has_sticky {
            self.scroll.sticky_frame.copy_range_from_cached(i, i, len, &k.sticky_frame, &mut k.sticky_remap);
        }
        k.shift[i..end].copy_from_slice(&k.prev_shift[i..end]);
        if need_sync_own_inh {
            sync_own_inh_range(&self.tree, inh_scratch, &mut k.shift, i, end);
        }
        k.remap_shift_origins_range(i, len);
        let root_starts = merged_ranges.map(|r| r[0]);
        debug_assert_eq!(k.recs[i..end].len(), len);
        let fast_ok = slot == 0
            && bases[0] as u32 == inst_lo
            && active_extras_zero(any_range_mask, root_starts, bases)
            && copy_zero_delta_recs(&k.prev[i..end], &mut k.recs[i..end], &k.prev_rec_extras, &mut k.rec_extras, any_range_mask, all_kept_copy, extras_contig.then_some(extras_span).flatten(), None);
        if !fast_ok { cold::rebase_recs_fallback(k, (i, i, len), inst_lo, root_starts, bases, None); }
        let parent_node = self.tree.node(parent);
        let p_clips = shift::node_clips_hits(parent_node);
        let mut parent_rec = k.recs[parent];
        let mut parent_shift = k.shift[parent];
        let mut sib = i;
        while sib < end {
            let closed = k.recs[sib];
            if !closed.keep() { parent_rec.set_keep(false); }
            if !closed.layout_vis() { parent_rec.set_layout_vis(false); }
            if closed.has_marker() { parent_rec.set_has_marker(true); }
            shift::fold_child_into(parent_node, p_clips, &mut parent_shift, closed, &mut k.shift[sib]);
            sib += k.subtree_len[sib] as usize;
        }
        k.recs[parent] = parent_rec;
        k.shift[parent] = parent_shift;
        if bank::ENABLED && !k.swapped_from_bank && !k.has_lifted && k.bank.has_prev_guard() && end > i {
            k.bank.record_kept_span(i as u32, end as u32, i as u32, &self.tree);
        }
        if slot == 0 && ihi > ilo { k.record_clean_inst_span(bases[0], ilo, ihi - ilo); }
        k.kept += len;
        k.unshifted_kept += len;
        k.pass_unshifted_hits = k.pass_unshifted_hits.saturating_add(len as u64);
        #[cfg(any(test, feature = "test-helpers"))]
        note_sibling_bulk_copy(sib_count);
        end
    }

    #[inline(never)]
    fn keep_copy(&mut self, i: usize, o: usize, end: usize, glyph_count: &mut usize) {
        let len = end - i;
        let (r, bases) = self.begin_kept_copy(o);
        shift::copy_kept_visible(self, r, bases, glyph_count, None);
        let dense = self.paint.keep.or_init().subtrees_dense_preorder(i, o, len);
        let k = if dense {
            {
                let state::PaintState { drawn, drawn_scale, seen, spatial, keep, .. } = &mut self.paint;
                let k = keep.or_insert();
                if (k.prev_shift[o].extra_flags & shift::HAS_TRUE_OUTLINE) != 0 { cold::keep_true_outlines(&self.tree, &mut self.text, k, i, end); }
                copy_kept_node_meta(drawn, drawn_scale, seen, spatial, k, (i, o, len));
            }
            let need_sync_own_inh = copy_and_remap_subtree_inh(&self.tree, &mut self.paint, i, o, len);
            // Records for the next paint, as if it had painted them here.
            let state::PaintState { inh_scratch, keep, .. } = &mut self.paint;
            let k = keep.or_insert();
            if self.tree.has_sticky {
                self.scroll.sticky_frame.copy_range_from_cached(i, o, len, &k.sticky_frame, &mut k.sticky_remap);
            }
            k.shift[i..end].copy_from_slice(&k.prev_shift[o..o + len]);
            if need_sync_own_inh {
                sync_own_inh_range(&self.tree, inh_scratch, &mut k.shift, i, end);
            }
            k.remap_shift_origins_range(i, len);
            let root_parent = self.tree.parent_of(i).map_or(NONE, |pr| pr as u32);
            let root_starts = if (r.range_mask & RANGE_STD_MASK) != 0 { r.extra_starts(&k.prev_rec_extras) } else { [0; 7] };
            let fast_ok = o == i
                && r.capture_slot() == 0
                && bases[0] as u32 == r.inst_start
                && active_extras_zero(r.range_mask, root_starts, bases)
                && {
                    let prev_recs = &k.prev[o..o + len];
                    let span = (r.kept_copy() && r.range_mask != 0).then(|| kept_subtree_extras_span(prev_recs, r, k.prev_rec_extras.len())).flatten();
                    copy_zero_delta_recs(prev_recs, &mut k.recs[i..end], &k.prev_rec_extras, &mut k.rec_extras, r.range_mask, r.kept_copy(), span, (r.parent_slot != root_parent).then_some(root_parent))
                };
            if !fast_ok { cold::rebase_recs_fallback(k, (i, o, len), r.inst_start, root_starts, bases, Some(root_parent)); }
            if bank::ENABLED && !k.swapped_from_bank && !k.has_lifted && k.bank.has_prev_guard() && end > i {
                k.bank.record_kept_span(i as u32, end as u32, o as u32, &self.tree);
            }
            k
        } else {
            sparse::copy_kept_subtree(self, i, o, len, r, bases);
            self.paint.keep.or_insert()
        };
        k.unshifted_kept += len;
        k.pass_unshifted_hits = k.pass_unshifted_hits.saturating_add(len as u64);
        self.finish_kept_copy(i, o, len, r.inst_start, bases[0], dense.then_some([0.0, 0.0]));
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintKeepCopyCoreExt {
    fn classify_unclean_node(&self, i: usize) -> PaintKeepMissReason;
    fn classify_shift_plan_miss(&self, o: usize, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), inh_base: u64) -> PaintKeepMissReason;
    fn record_unfit_miss_cold(&mut self, i: usize);
    fn record_unclean_miss_cold(&mut self, i: usize);
    fn try_keep_layout_shifted_cold(&mut self, i: usize, p0_hint: Option<(&rune_motion::Presented, Option<([f64; 2], u32)>)>, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold_buf: Option<&InhCold>, inh: u64, inh_base: u64, glyph_count: &mut usize) -> Option<Option<usize>>;
    fn keep_or_paint(&mut self, i: usize, p0_hint: Option<(&rune_motion::Presented, Option<([f64; 2], u32)>)>, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold_buf: Option<&InhCold>, glyph_count: &mut usize, tree_order: bool) -> Option<usize>;
    fn keep_replay_clean(&mut self, i: usize, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold_buf: Option<&InhCold>, inh: u64, inh_base: u64, glyph_count: &mut usize, tree_order: bool) -> Option<usize>;
    fn begin_kept_copy(&mut self, o: usize) -> (PaintRec, KeepBases);
    fn finish_kept_copy(&mut self, i: usize, o: usize, len: usize, r_inst0: u32, inst_at: usize, dot_shift: Option<[f32; 2]>);
    fn can_coalesce_keep_siblings(&self, i: usize, o: usize, r: PaintRec, inh: u64, layer: u32, vp_changed: bool, tree_order: bool) -> bool;
    fn remap_kept_inh_range(&mut self, i: usize, o: usize, len: usize) -> bool;
    fn keep_copy_siblings(&mut self, i: usize, first_end: usize, inh: u64, glyph_count: &mut usize) -> usize;
    fn keep_copy(&mut self, i: usize, o: usize, end: usize, glyph_count: &mut usize);
}

#[inline(always)]
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn try_extend_keep_sibling(
    tree: &crate::runtime::types::TreeState,
    k: &PaintKeep,
    spatial: &crate::runtime::paint::spatial::SpatialTree,
    sticky: &inh::StickyFrameTable,
    scene: &rune_motion::Scene,
    layer_order: &[u32],
    (row_dy, row_dy_exact, row_phase_pt): (&[f32], &[f64], &[f64]),
    (i, next, parent, slot, first_sticky, inh, inst_hi, order_pos): (usize, usize, usize, u8, u16, u64, u32, usize),
    (tree_order, has_sticky, need_spatial_check, has_row_dy, has_row_dy_exact, has_row_phase, has_prev_dot_cycles): (bool, bool, bool, bool, bool, bool, bool),
    cull_shift: Option<&(u16, [f32; 4], [f32; 4])>,
    merged_ranges: [[u32; 2]; 7],
) -> Option<(PaintRec, shift::ShiftRec, usize, u32, [[u32; 2]; 7])> {
    let node_next = tree.node(next);
    let spatial_bad = if need_spatial_check { match cull_shift {
        Some(&(sid, _, _)) => spatial.is_owner_of_top(next) || spatial.prev_sid_of(next) != sid,
        None => !spatial.can_reuse_keep_node(next, next),
    } } else { false };
    if node_next.parent() != Some(parent) || node_next.hidden() || node_next.vis_flags.raise()
        || node_next.above.is_some() || node_next.material.is_some() || node_next.vis.has_surface()
        || node_next.virtual_list() || node_next.scroll.is_some() || node_next.sticky.is_some()
        || spatial_bad
        || (k.scan_flags[next] & (SCAN_CLEAN | SCAN_KEEP | SCAN_LIFTED_EXCL)) != (SCAN_CLEAN | SCAN_KEEP)
        || (tree_order && layer_order.get(order_pos + (next - i)).copied() != Some(next as u32))
        || (has_sticky && (sticky.is_ancestor(next) || k.sticky_frame.raw_idx(next) != first_sticky))
        || (has_row_dy && row_dy.get(next).is_some_and(|&v| v != 0.0))
        || (has_row_dy_exact && row_dy_exact.get(next).is_some_and(|&v| v != 0.0))
        || (has_row_phase && row_phase_pt.get(next).is_some_and(|&v| v != 0.0))
    {
        return None;
    }
    let (r_next, sr_next, next_len) = (k.prev[next], k.prev_shift[next], k.subtree_len[next] as usize);
    let next_end = next + next_len;
    let r_next_inst = r_next.inst(&k.prev_rec_extras);
    if !r_next.keep() || r_next.capture_slot() != slot || r_next.inh != inh
        || (r_next.range_mask & (RANGE_HELP | RANGE_DROP | RANGE_IMAGES)) != 0
        || (sr_next.flags & shift::HAS_OUTLINE_GLYPH) != 0
        || next_len == 0 || next_end > tree.slot_cap() || r_next.subtree_len as usize != next_len
        || (has_prev_dot_cycles && k.has_prev_dot_cycle_in_subtree(next))
        || r_next_inst[0] != inst_hi || !scene_access::is_presented_at(tree, scene, next, node_next.id)
        || cull_shift.is_some_and(|&(_, pc, cc)| !spatial_empty::reusable_across_cull_shift(tree, next, next_end, r_next, sr_next, pc, cc))
    {
        return None;
    }
    let (mut cand, mut rem) = (merged_ranges, r_next.range_mask & RANGE_STD_MASK);
    while rem != 0 {
        let idx = rem.trailing_zeros() as usize;
        let pair = r_next.range(&k.prev_rec_extras, 1u8 << idx);
        if pair[1] > pair[0] {
            if cand[idx][1] == 0 { cand[idx] = pair; }
            else if cand[idx][1] == pair[0] { cand[idx][1] = pair[1]; }
            else { return None; }
        }
        rem &= rem - 1;
    }
    Some((r_next, sr_next, next_end, r_next_inst[1], cand))
}

#[inline(always)]
fn copy_kept_node_meta(
    drawn: &mut [[f32; 4]],
    drawn_scale: &mut Vec<f32>,
    seen: &mut state::BitVec,
    spatial: &mut crate::runtime::paint::spatial::SpatialTree,
    k: &mut PaintKeep,
    (i, o, len): (usize, usize, usize),
) {
    if len == 0 { return; }
    drawn[i..i + len].copy_from_slice(&k.drawn[o..o + len]);
    spatial.copy_kept_node_sids(i, o, len);
    if !k.drawn_scale.is_empty() || !drawn_scale.is_empty() { cold::copy_kept_drawn_scale(drawn_scale, drawn.len(), &k.drawn_scale, (i, o, len)); }
    seen.copy_range_from(i, &k.seen, o, len);
    k.copy_scene_stamps(i, o, len);
}

#[inline(always)]
fn active_extras_zero(range_mask: u8, root_starts: [u32; 7], bases: KeepBases) -> bool {
    let mut rem = range_mask & RANGE_STD_MASK;
    while rem != 0 {
        let idx = rem.trailing_zeros() as usize;
        if bases[idx + 1] as u32 != root_starts[idx] {
            return false;
        }
        rem &= rem - 1;
    }
    true
}

#[inline(always)]
fn kept_subtree_extras_span(sub_recs: &[PaintRec], root: PaintRec, prev_extras_len: usize) -> Option<(usize, usize)> {
    let lo = root.extra_base() as usize;
    let last = sub_recs.iter().rev().find(|p| p.range_mask != 0)?;
    let hi = last.extra_base() as usize + last.range_mask.count_ones() as usize;
    (hi > lo && hi <= prev_extras_len).then_some((lo, hi))
}

#[inline(always)]
fn merge_kept_extras_span(span: &mut Option<(usize, usize)>, sub_recs: &[PaintRec], root: PaintRec, prev_extras_len: usize) -> bool {
    if !root.kept_copy() {
        return false;
    }
    if root.range_mask == 0 {
        return true;
    }
    let Some((lo, hi)) = kept_subtree_extras_span(sub_recs, root, prev_extras_len) else {
        return false;
    };
    match span {
        None => {
            *span = Some((lo, hi));
            true
        }
        Some((_, cur_hi)) if *cur_hi == lo => {
            *cur_hi = hi;
            true
        }
        Some(_) => false,
    }
}

/// Bulk-copies `prev_recs` (and its contiguous pre-order `prev_extras` span when already compacted
/// by a prior unshifted `kept_copy`) on zero-delta `o == i` base-stream hits. Returns `false`
/// without mutating outputs when the caller must fall back to per-record `rebase_with_deltas`.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn copy_zero_delta_recs(
    prev_recs: &[PaintRec],
    dst_recs: &mut [PaintRec],
    prev_extras: &[[u32; 2]],
    cur_extras: &mut Vec<[u32; 2]>,
    any_range_mask: u8,
    all_kept_copy: bool,
    extras_span: Option<(usize, usize)>,
    root_parent: Option<u32>,
) -> bool {
    if any_range_mask == 0 {
        #[cfg(debug_assertions)]
        cold::debug_check_zero_delta(prev_recs, all_kept_copy, None);
        dst_recs.copy_from_slice(prev_recs);
        if !all_kept_copy {
            for dst in dst_recs.iter_mut() {
                dst.flags |= REC_FLAG_KEPT_COPY;
            }
        }
        if let (Some(parent_slot), Some(first)) = (root_parent, dst_recs.first_mut()) {
            first.parent_slot = parent_slot;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        note_zero_delta_copy(false);
        return true;
    }
    if !all_kept_copy {
        return false;
    }
    let Some((src_lo, src_hi)) = extras_span else {
        return false;
    };
    let count = src_hi - src_lo;
    if cur_extras.len().saturating_add(count) > EXTRA_NONE as usize {
        return false;
    }
    #[cfg(debug_assertions)]
    cold::debug_check_zero_delta(prev_recs, all_kept_copy, Some((any_range_mask, src_lo, src_hi)));
    let extra_delta = (cur_extras.len() as u32).wrapping_sub(src_lo as u32);
    cur_extras.extend_from_slice(&prev_extras[src_lo..src_hi]);
    dst_recs.copy_from_slice(prev_recs);
    if extra_delta != 0 {
        for dst in dst_recs.iter_mut() {
            if dst.range_mask != 0 {
                dst.extra_base_and_slot = dst.extra_base_and_slot.wrapping_add(extra_delta);
            }
        }
    }
    if let (Some(parent_slot), Some(first)) = (root_parent, dst_recs.first_mut()) {
        first.parent_slot = parent_slot;
    }
    #[cfg(any(test, feature = "test-helpers"))]
    note_zero_delta_copy(true);
    true
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static SIBLING_BULK: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    static ZERO_DELTA_COPY: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}
#[cfg(any(test, feature = "test-helpers"))]
fn note_sibling_bulk_copy(siblings: usize) { SIBLING_BULK.with(|c| { let (n, a) = c.get(); c.set((n.saturating_add(1), a.saturating_add(siblings))); }); }
#[cfg(any(test, feature = "test-helpers"))]
fn note_zero_delta_copy(with_extras: bool) { ZERO_DELTA_COPY.with(|c| { let (a, b) = c.get(); c.set(if with_extras { (a, b.saturating_add(1)) } else { (a.saturating_add(1), b) }); }); }
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn reset_sibling_bulk_copy_stats() { SIBLING_BULK.with(|c| c.set((0, 0))); }
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn sibling_bulk_copy_stats() -> (usize, usize) { SIBLING_BULK.with(std::cell::Cell::get) }
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn reset_zero_delta_copy_stats() { ZERO_DELTA_COPY.with(|c| c.set((0, 0))); }
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn zero_delta_copy_stats() -> (usize, usize) { ZERO_DELTA_COPY.with(std::cell::Cell::get) }
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn check_kept_subtree_extras_span(sub_recs: &[PaintRec], root: PaintRec, prev_extras_len: usize) -> Option<(usize, usize)> {
    kept_subtree_extras_span(sub_recs, root, prev_extras_len)
}
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn check_copy_zero_delta_recs(prev_recs: &[PaintRec], dst_recs: &mut [PaintRec], prev_extras: &[[u32; 2]], cur_extras: &mut Vec<[u32; 2]>, any_range_mask: u8, all_kept_copy: bool) -> bool {
    let span = (all_kept_copy && any_range_mask != 0)
        .then(|| prev_recs.first().and_then(|&r| kept_subtree_extras_span(prev_recs, r, prev_extras.len())))
        .flatten();
    copy_zero_delta_recs(prev_recs, dst_recs, prev_extras, cur_extras, any_range_mask, all_kept_copy, span, None)
}
