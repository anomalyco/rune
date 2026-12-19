//! Upload-prefix certification across stationary retained layers (`El::retained_layer`).
//!
//! When a stationary retained layer is mounted, `RuntimeCore::instances` holds the composited
//! stream `[base_prefix, spliced_retained, base_suffix]` while `PaintKeep::instances` holds the
//! previous frame's non-retained base stream. This module snapshots the previous composited
//! geometry right before `PresentBridge::begin_paint` swaps `base_instances` back in, certifies
//! the unshifted `[0..z_slot)` base prefix via `PaintKeep`, and advances past an unchanged
//! reused single stationary `Direct` layer (up to `[0..total)` when the trailing base suffix is
//! also unchanged).

#![forbid(unsafe_code)]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use super::spans::classify_layer_and_effect;
use super::*;
use crate::present::{
    CompositingMode, FrameId, LayerContentKey, PresentBridge, PresentedFrame, RetainedLayerId,
    sample_translation_px,
};

/// Maximum pre-child box instances compared on an open ancestor container along the root-to-dirty
/// spine (matching `certify.rs`).
const MAX_ANCESTOR_BOX_INSTANCES: usize = 8;

/// Maximum nested balanced in-place `SELF_LAYER` containers descended along the prefix spine.
const MAX_SPINE_SELF_LAYERS: usize = 16;

#[derive(Clone, Copy)]
struct OpenSelfLayer {
    node: usize,
    node_end: usize,
    opened_layers: usize,
    now_end_inst: usize,
    was_end_inst: usize,
}

impl OpenSelfLayer {
    const EMPTY: Self = Self {
        node: 0,
        node_end: 0,
        opened_layers: 0,
        now_end_inst: 0,
        was_end_inst: 0,
    };
}

#[inline]
fn try_close_open_self_layer(
    live: &[Instance],
    prev: &[Instance],
    ol: OpenSelfLayer,
    frontier: usize,
    walk_limit: usize,
) -> Option<(usize, u64)> {
    if ol.now_end_inst != ol.was_end_inst
        || ol.now_end_inst > walk_limit
        || frontier != ol.now_end_inst.saturating_sub(ol.opened_layers)
    {
        return None;
    }
    let (cur_close, prev_close) = (
        live.get(frontier..ol.now_end_inst)?,
        prev.get(frontier..ol.now_end_inst)?,
    );
    if !crate::render::upload::same(cur_close, prev_close) {
        return None;
    }
    Some((ol.now_end_inst, ol.opened_layers as u64))
}

/// Snapshot of a single stationary `Direct` retained layer from the previous frame's composited
/// stream, used to advance certified upload prefixes past an unchanged reused layer.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct PrevSingleRetainedLayer {
    frame_id: FrameId,
    layer_id: RetainedLayerId,
    content_key: LayerContentKey,
    content_hash: u64,
    z_slot: usize,
    inserted: usize,
    outer_clip_bits: [u32; 4],
    bounds_px_bits: [u32; 4],
    dx_bits: u32,
    dy_bits: u32,
    fade_scroll_y_bits: u32,
    stationary_direct: bool,
    has_layers: bool,
    has_effects: bool,
}

/// Snapshot of the previous frame's composited retained layout captured right before
/// `PresentBridge::begin_paint` swaps `base_instances` back into `RuntimeCore::instances`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct PrevRetainedUpload {
    #[doc(hidden)] pub comp_len: usize,
    #[doc(hidden)] pub base_len: usize,
    #[doc(hidden)] pub first_z_slot: usize,
    #[doc(hidden)] pub single: Option<PrevSingleRetainedLayer>,
    shifts: [(u32, u32); spans::MAX_RETAINED_SHIFT_SLOTS],
    shift_count: u8,
    pass0_inst_end: Option<usize>,
}

#[inline]
fn single_retained_sig_for_frame(
    bridge: &PresentBridge,
    frame: &PresentedFrame,
    composited: &[Instance],
) -> Option<PrevSingleRetainedLayer> {
    if !bridge.has_base_stream()
        || bridge.contents.len() != 1
        || bridge.shifts.entries.len() != 1
        || bridge.last_composited_frame_id() != Some(frame.frame_id)
    {
        return None;
    }
    let content = &bridge.contents[0];
    let entry = bridge.shifts.entries[0];
    if entry.z_slot != content.z_slot || entry.inserted == 0 {
        return None;
    }
    let sample = frame.layer(content.layer_id)?;
    if !sample.is_visible() {
        return None;
    }
    let mut stationary_direct =
        sample.compositing == CompositingMode::Direct && !sample.has_active_motion;
    let outer_clip = if stationary_direct {
        match rune_present::composite::sample_outer_clip_px(sample, frame.viewport, frame.dpi_scale)
        {
            Some(c) => c,
            None => {
                stationary_direct = false;
                [0.0; 4]
            }
        }
    } else {
        [0.0; 4]
    };
    let s = if frame.dpi_scale.is_finite() && frame.dpi_scale > 0.0 { frame.dpi_scale } else { 1.0 };
    // Match `rune_present::composite::sample_bounds_px` (for `!sample.has_active_motion`), so any
    // synthesized outer `Direct` wrapper `Kind::Layer` rect change invalidates certification.
    let bounds_px = [
        (sample.screen_bounds.x * s).round(),
        (sample.screen_bounds.y * s).round(),
        (sample.screen_bounds.w * s).round(),
        (sample.screen_bounds.h * s).round(),
    ];
    let (dx_px, dy_px) = sample_translation_px(sample, content, frame.dpi_scale);
    let fade_scroll_y_bits = content.scroll_fade.map_or(0, |_| sample.scroll_offset.y.to_bits());
    let end = entry.z_slot.checked_add(entry.inserted)?;
    let slice = composited.get(entry.z_slot..end)?;
    let (has_layers, has_effects, balanced) = classify_layer_and_effect(slice);
    if !balanced {
        return None;
    }
    Some(PrevSingleRetainedLayer {
        frame_id: frame.frame_id,
        layer_id: content.layer_id,
        content_key: content.key,
        content_hash: content.content_hash,
        z_slot: entry.z_slot,
        inserted: entry.inserted,
        outer_clip_bits: outer_clip.map(f32::to_bits),
        bounds_px_bits: bounds_px.map(f32::to_bits),
        dx_bits: dx_px.to_bits(),
        dy_bits: dy_px.to_bits(),
        fade_scroll_y_bits,
        stationary_direct,
        has_layers,
        has_effects,
    })
}

impl PaintBuildUploadPrefixRetainedCoreExt for RuntimeCore {
    /// Captures the atomic CPU-composited single retained-layer signature from the exact `frame`
    /// just spliced into `self.instances` (never re-querying a racy `ThreadedPresenter` frame).
    #[inline]
    fn record_active_retained_upload_sig(
        &mut self,
        bridge: &PresentBridge,
        frame: &PresentedFrame,
    ) {
        let sig = single_retained_sig_for_frame(bridge, frame, &self.instances);
        if sig.is_some() {
            self.paint.fast.or_insert().upload_prefix.active_retained_single = sig;
        } else if let Some(fast) = self.paint.fast.get_mut() {
            fast.upload_prefix.active_retained_single = None;
        }
    }

    /// Clears the active retained-layer upload signature when no retained layer was composited.
    #[inline]
    fn clear_active_retained_upload_sig(&mut self) {
        if let Some(fast) = self.paint.fast.get_mut() {
            fast.upload_prefix.active_retained_single = None;
        }
    }

    /// Snapshots the previous frame's composited retained-layer geometry into
    /// `UploadPrefixTracker` right before `PresentBridge::begin_paint` swaps `base_instances`
    /// back into `self.instances`.
    #[inline]
    fn record_retained_upload_prefix_baseline(&mut self) {
        let (active_sig, pass0_inst_end) = self.paint.fast.get_mut().map_or((None, None), |fast| {
            (fast.upload_prefix.active_retained_single.take(), fast.upload_prefix.active_pass0_inst_end)
        });
        let Some(bridge) = self.paint.present.as_deref() else {
            if let Some(fast) = self.paint.fast.get_mut() {
                fast.upload_prefix.retained_prev = None;
            }
            return;
        };
        if !bridge.has_base_stream() && !bridge.has_pose_diverged_baseline() {
            if let Some(fast) = self.paint.fast.get_mut() {
                fast.upload_prefix.retained_prev = None;
            }
            return;
        }
        if bridge.is_manual_active() || bridge.has_uncomposited_frame() || bridge.has_pose_diverged_baseline() {
            if let Some(fast) = self.paint.fast.get_mut() {
                fast.invalidate_upload_prefix();
            }
            return;
        }
        let first_z_slot = bridge
            .shifts
            .entries
            .iter()
            .find(|e| e.inserted > 0)
            .map_or(bridge.base_instances.len(), |e| e.z_slot);
        let single = active_sig.filter(|sig| {
            bridge.last_composited_frame_id() == Some(sig.frame_id)
                && bridge.contents.len() == 1
                && bridge.contents[0].layer_id == sig.layer_id
                && bridge.contents[0].key == sig.content_key
                && bridge.contents[0].content_hash == sig.content_hash
        });
        let (comp_len, base_len) = (self.instances.len(), bridge.base_instances.len());
        let (shifts, shift_count) = spans::collect_coalesced_shifts(&bridge.shifts.entries, base_len, comp_len)
            .unwrap_or(([(0, 0); spans::MAX_RETAINED_SHIFT_SLOTS], u8::MAX));
        self.paint.fast.or_insert().upload_prefix.retained_prev = Some(PrevRetainedUpload {
            comp_len, base_len, first_z_slot, single, shifts, shift_count, pass0_inst_end,
        });
    }

    /// Certifies the unshifted `[0..z_slot)` base prefix (and advances past an unchanged reused
    /// single stationary `Direct` layer, up to `[0..total)` when the trailing base suffix is also
    /// unchanged) while a stationary retained layer is mounted.
    fn compute_retained_certified_upload_prefix(&self) -> spans::CertifiedUploadRanges {
        let Some(fast) = self.paint.fast.get() else {
            return spans::CertifiedUploadRanges::EMPTY;
        };
        let t = &fast.upload_prefix;
        let k = self.paint.keep.or_init();
        let tree_order = fast.last_build_tree_order;
        if t.prev_stream_gen == 0
            || self.instances.len() < MIN_UPLOAD_PREFIX_INSTANCES
            || t.prev_len < MIN_UPLOAD_PREFIX_INSTANCES
            || !k.on
            || !k.recording
            || k.off_once
            || k.instances.len() != t.prev_keep_len
            || !self.cert_frame_preconditions()
        {
            return spans::CertifiedUploadRanges::EMPTY;
        }
        #[cfg(debug_assertions)]
        if k.check_mismatches != t.check_mismatches_before
            || k.verify_mismatches != t.verify_mismatches_before
        {
            return spans::CertifiedUploadRanges::EMPTY;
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
            return spans::CertifiedUploadRanges::EMPTY;
        }

        let Some(bridge) = self.paint.present.as_deref() else {
            return spans::CertifiedUploadRanges::EMPTY;
        };
        if !bridge.has_base_stream() {
            return spans::CertifiedUploadRanges::EMPTY;
        }

        #[cfg(any(test, feature = "test-helpers"))]
        t.cert_scans.set(t.cert_scans.get() + 1);

        let cur_first_z_slot = bridge
            .shifts
            .entries
            .iter()
            .find(|e| e.inserted > 0)
            .map_or(bridge.base_instances.len(), |e| e.z_slot);
        let prev_first_z_slot = t
            .retained_prev
            .map_or(k.instances.len(), |s| s.first_z_slot);
        let base_prefix_cap = cur_first_z_slot
            .min(prev_first_z_slot)
            .min(bridge.base_instances.len())
            .min(k.instances.len())
            .min(self.instances.len());

        let total_len = self.instances.len();
        let shared_len = total_len.min(t.prev_len);
        let (custom_limit_raw, custom_suffix_floor) = self.custom_layer_draw_bounds(shared_len);
        let custom_limit = custom_limit_raw.min(t.prev_loop_dirty_min);
        let walk_limit = base_prefix_cap.min(custom_limit);

        let (mut frontier, mut proof_compared, mut prefix_has_layers) =
            self.certify_prefix_spine(n, tree_order, walk_limit, &bridge.base_instances);

        let single_info = t.retained_prev.and_then(|prev| {
            let prev_s = prev.single?;
            let cur_s = t.active_retained_single?;
            if bridge.last_composited_frame_id() != Some(cur_s.frame_id)
                || bridge.shifts.entries.len() != 1
                || cur_s.z_slot != prev_s.z_slot
                || cur_s.inserted != prev_s.inserted
                || total_len != bridge.base_instances.len().saturating_add(cur_s.inserted)
                || prev.comp_len != prev.base_len.saturating_add(prev_s.inserted)
            {
                return None;
            }
            let no_effects = !cur_s.has_effects && !prev_s.has_effects;
            let unchanged = cur_s.stationary_direct
                && prev_s.stationary_direct
                && cur_s.layer_id == prev_s.layer_id
                && cur_s.content_key == prev_s.content_key
                && cur_s.content_hash == prev_s.content_hash
                && cur_s.outer_clip_bits == prev_s.outer_clip_bits
                && cur_s.bounds_px_bits == prev_s.bounds_px_bits
                && cur_s.dx_bits == prev_s.dx_bits
                && cur_s.dy_bits == prev_s.dy_bits
                && cur_s.fade_scroll_y_bits == prev_s.fade_scroll_y_bits
                && no_effects;
            let ret_start = cur_s.z_slot;
            let ret_end = cur_s.z_slot.checked_add(cur_s.inserted)?;
            let at_depth_zero = bridge
                .contents
                .first()
                .and_then(|c| self.tree.node_index.get(&c.root_node).copied())
                .is_some_and(|mut idx| {
                    while let Some(p) = self.tree.nodes[idx].parent() {
                        if (k.shift[p].flags & shift::SELF_LAYER) != 0 {
                            return false;
                        }
                        idx = p;
                    }
                    true
                });
            let clear_custom = ret_end <= custom_limit_raw || ret_start >= custom_suffix_floor;
            let clear_loop = t.prev_loop_dirty_min >= t.prev_loop_dirty_max_end
                || ret_end <= t.prev_loop_dirty_min
                || ret_start >= t.prev_loop_dirty_max_end;
            Some((
                prev,
                cur_s,
                unchanged,
                at_depth_zero,
                clear_custom && clear_loop,
                no_effects,
            ))
        });

        // If `[0..z_slot)` is clean and the single stationary `Direct` retained layer at `z_slot`
        // is unchanged and balanced at depth 0, advance `frontier` past the retained slice.
        if let Some((_, cur_s, true, true, true, true)) = single_info
            && frontier == cur_s.z_slot
            && cur_s.z_slot + cur_s.inserted <= custom_limit
        {
            frontier = cur_s.z_slot + cur_s.inserted;
            prefix_has_layers |= cur_s.has_layers;
        }

        let base_len = bridge.base_instances.len();
        let shift_pair = t.retained_prev.and_then(|prev| {
            if prev.shift_count == u8::MAX || t.prev_len != prev.comp_len || k.instances.len() != prev.base_len {
                return None;
            }
            let (cur_shifts, cur_count) = spans::collect_coalesced_shifts(&bridge.shifts.entries, base_len, total_len)?;
            Some((prev, cur_shifts, cur_count as usize))
        });

        // Certify trailing base suffix across matching shift layouts (including multi-retained,
        // mutated-in-place retained, and unchanged lifted tails), merging an adjacent unchanged
        // single retained layer into the prefix or suffix when eligible.
        let mut suffix_len = 0usize;
        if let Some((prev, cur_shifts, cur_count)) = shift_pair
            && total_len == prev.comp_len
            && base_len == prev.base_len
        {
            let cur_total = total_len - base_len;
            let cur_last_z = cur_count.checked_sub(1).map_or(0, |i| cur_shifts[i].0 as usize);
            let prev_last_z = (prev.shift_count as usize).checked_sub(1).map_or(0, |i| prev.shifts[i].0 as usize);
            let tail_base_start = cur_last_z.max(prev_last_z);
            let tail_comp_start = tail_base_start + cur_total;
            let tail_len = base_len.saturating_sub(tail_base_start);
            let tail_floor_comp = frontier.max(tail_comp_start).max(custom_suffix_floor).max(t.prev_loop_dirty_max_end);
            let lifted_ok = !k.has_lifted
                || certify::pass0_inst_end(self, n, tree_order).is_some_and(|p0| {
                    prev.pass0_inst_end == Some(p0) && t.prev_pass0_inst_end == Some(p0)
                        && p0 <= base_len && base_len - p0 <= certify::MAX_DIRECT_SUFFIX_COMPARE
                });
            let (mut tail_suffix_len, mut tail_has_layers) = (0usize, false);
            if lifted_ok && tail_len > 0 && tail_len <= certify::MAX_DIRECT_SUFFIX_COMPARE && tail_floor_comp <= tail_comp_start {
                let cur_tail = &bridge.base_instances[tail_base_start..];
                let (hl_c, he_c, bal_c) = classify_layer_and_effect(cur_tail);
                if !he_c && bal_c {
                    proof_compared += tail_len as u64;
                    if crate::render::upload::same(cur_tail, &k.instances[tail_base_start..]) {
                        (tail_suffix_len, tail_has_layers) = (tail_len, hl_c);
                    }
                }
            }
            if lifted_ok && tail_suffix_len == 0 && tail_len > 0 && tail_floor_comp < total_len {
                let base_suffix_floor = tail_floor_comp.saturating_sub(cur_total).max(tail_base_start);
                (tail_suffix_len, tail_has_layers) = self.compute_certified_upload_suffix_in(
                    n, tree_order, base_suffix_floor, base_len, &mut proof_compared,
                );
            }
            #[cfg(debug_assertions)]
            if tail_suffix_len > 0 {
                debug_assert!(crate::render::upload::same(
                    &self.instances[total_len - tail_suffix_len..total_len],
                    &k.instances[base_len - tail_suffix_len..base_len],
                ));
            }
            if let Some((_, cur_s, true, true, true, true)) = single_info
                && frontier == cur_s.z_slot + cur_s.inserted
                && tail_suffix_len == tail_len && tail_len > 0
            {
                frontier = total_len;
                prefix_has_layers |= tail_has_layers;
            } else if lifted_ok
                && let Some((_, cur_s, true, true, true, true)) = single_info
                && frontier < cur_s.z_slot && tail_suffix_len == tail_len
                && cur_s.z_slot >= custom_suffix_floor && cur_s.z_slot >= t.prev_loop_dirty_max_end
            {
                suffix_len = cur_s.inserted + tail_suffix_len;
                prefix_has_layers |= cur_s.has_layers | tail_has_layers;
            } else if tail_suffix_len > 0 {
                suffix_len = tail_suffix_len;
                prefix_has_layers |= tail_has_layers;
            }
        }

        // Collect interior clean spans in `[frontier..walk_limit)`, admit an unchanged single
        // retained slice, and scan post-retained segments where cumulative shift matches.
        let suffix_start = total_len - suffix_len;
        let base_interior_cap = if k.has_lifted {
            certify::pass0_inst_end(self, n, tree_order).unwrap_or(0).min(walk_limit)
        } else {
            walk_limit
        };
        let (custom_b, loop_b) = ((custom_limit_raw, custom_suffix_floor), (t.prev_loop_dirty_min, t.prev_loop_dirty_max_end));
        let (mut clean_spans, mut span_count, interior_has_layers) = self.collect_interior_clean_spans(
            n, tree_order, frontier, suffix_start.min(shared_len).min(base_interior_cap),
            custom_b, loop_b, &mut proof_compared,
        );
        prefix_has_layers |= interior_has_layers;

        if let Some((_, cur_s, true, true, true, true)) = single_info {
            let (ret_start, ret_end) = (cur_s.z_slot, cur_s.z_slot + cur_s.inserted);
            if frontier < ret_start && ret_end <= suffix_start.min(shared_len) && ret_end <= u32::MAX as usize {
                let span = crate::render::upload::prefix::UploadCleanSpan::new(ret_start as u32, ret_end as u32);
                spans::merge_clean_span(&mut clean_spans, &mut span_count, span, cur_s.has_layers, &mut prefix_has_layers);
            }
        }

        let comp_win = (frontier, suffix_start.min(shared_len));
        if let Some((_, cur_s, _, ret_at_depth_zero, _, no_effects)) = single_info {
            if no_effects {
                self.merge_post_retained_clean_spans(
                    n, tree_order, (cur_s.z_slot, base_len, cur_s.inserted),
                    Some((cur_s.z_slot, cur_s.z_slot + cur_s.inserted, ret_at_depth_zero)),
                    comp_win, custom_b, loop_b, &mut clean_spans, &mut span_count,
                    &mut prefix_has_layers, &mut proof_compared,
                );
            }
        } else if let Some((prev, cur_shifts, cur_count)) = shift_pair {
            spans::for_each_matched_shift_segment(
                &cur_shifts[..cur_count], &prev.shifts[..prev.shift_count as usize],
                base_len.min(prev.base_len),
                |seg_b0, seg_b1, shift| {
                    self.merge_post_retained_clean_spans(
                        n, tree_order, (seg_b0, seg_b1, shift), None, comp_win, custom_b, loop_b,
                        &mut clean_spans, &mut span_count, &mut prefix_has_layers, &mut proof_compared,
                    );
                },
            );
        }

        let ranges = spans::CertifiedUploadRanges {
            prefix_len: frontier,
            suffix_len,
            clean_spans,
            span_count,
            proof_compared,
            prefix_has_layers,
        };
        if ranges.total_clean_instances() < MIN_UPLOAD_PREFIX_INSTANCES {
            return spans::CertifiedUploadRanges {
                proof_compared,
                ..spans::CertifiedUploadRanges::EMPTY
            };
        }

        #[cfg(debug_assertions)]
        {
            let check = |label: &str, s: usize, e: usize| {
                let (saw_layer, saw_effect, balanced) =
                    classify_layer_and_effect(&self.instances[s..e]);
                debug_assert!(
                    balanced && !saw_effect,
                    "retained certified upload {label} [{s}..{e}) unbalanced or had effect"
                );
                debug_assert!(
                    !saw_layer || ranges.prefix_has_layers,
                    "retained certified upload {label} [{s}..{e}) missing prefix_has_layers"
                );
            };
            if ranges.prefix_len > 0 {
                check("prefix", 0, ranges.prefix_len);
            }
            let mut prev_end = ranges.prefix_len;
            for &sp in &ranges.clean_spans[..ranges.span_count as usize] {
                let (s, e) = (sp.start as usize, sp.end as usize);
                debug_assert!(s >= prev_end && e <= suffix_start.min(shared_len) && s < e);
                prev_end = e;
                check("clean_span", s, e);
            }
            if ranges.suffix_len > 0 {
                check("suffix", suffix_start, total_len);
            }
        }

        ranges
    }

    /// Walks the leading paint spine inside `[0..walk_limit)` over base-stream buffer `live`,
    /// descending through balanced in-place `SELF_LAYER` containers via [`Self::self_layer_descent_ok`]
    /// and committing only at `layer_depth == 0` so `[0..prefix_len)` stays balanced.
    fn certify_prefix_spine(
        &self,
        n: usize,
        tree_order: bool,
        walk_limit: usize,
        live: &[Instance],
    ) -> (usize, u64, bool) {
        let k = self.paint.keep.or_init();
        let is_lifted_root = |idx: usize| -> bool {
            self.tree.nodes[idx].vis_flags.raise()
                || (tree_order && self.paint.is_lifted_anchor(idx))
        };

        let (mut frontier, mut proof_compared, mut pending_has_layers) = (0usize, 0u64, false);
        let (mut depth0_frontier, mut depth0_has_layers) = (0usize, false);
        let mut open_layers = [OpenSelfLayer::EMPTY; MAX_SPINE_SELF_LAYERS];
        let mut open_depth = 0usize;
        let mut cur = self.first_paint_child(tree_order, None, n);
        let mut verified_parent: Option<usize> = None;
        let mut steps = 0usize;

        while let Some(i) = cur {
            if steps >= n || frontier >= walk_limit {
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
            if now.capture_slot() != 0
                || was.capture_slot() != 0
                || now.inst_start as usize != frontier
                || was.inst_start as usize != frontier
            {
                break;
            }
            if let Some(p) = self.tree.nodes[i].parent()
                && verified_parent != Some(p)
            {
                let po = k.old[p];
                if po == NONE || !certify::exported_inh_exact_eq(self, p, po as usize) {
                    break;
                }
                verified_parent = Some(p);
            }
            let (end, was_end) = (now.end as usize, was.end as usize);
            if end <= i || end > n || was_end <= o || was_end > k.prev.len() {
                break;
            }

            if self.subtree_is_unshifted_keep_copy(i, o_raw, walk_limit) {
                if (now_shift.flags & shift::HAS_LAYER) != 0 {
                    pending_has_layers = true;
                }
                frontier = now.inst_end(&k.rec_extras) as usize;
                if open_depth == 0 {
                    depth0_frontier = frontier;
                    depth0_has_layers |= pending_has_layers;
                }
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
                        if open_depth > 0 && open_layers[open_depth - 1].node == parent {
                            let ol = open_layers[open_depth - 1];
                            let Some((nf, cmp)) = try_close_open_self_layer(
                                live,
                                &k.instances,
                                ol,
                                frontier,
                                walk_limit,
                            ) else {
                                break None;
                            };
                            frontier = nf;
                            proof_compared += cmp;
                            open_depth -= 1;
                            if open_depth == 0 {
                                depth0_frontier = frontier;
                                depth0_has_layers |= pending_has_layers;
                            }
                        } else {
                            let po = k.old[parent];
                            if po == NONE
                                || k.recs[parent].inst_end(&k.rec_extras) as usize != frontier
                                || k.prev
                                    .get(po as usize)
                                    .is_none_or(|pr| pr.inst_end(&k.prev_rec_extras) as usize != frontier)
                            {
                                break None;
                            }
                        }
                        u = parent;
                    }
                } else {
                    let next_cur = (end < n).then_some(end);
                    let mut close_ok = true;
                    while open_depth > 0
                        && next_cur.is_none_or(|nc| nc >= open_layers[open_depth - 1].node_end)
                    {
                        let ol = open_layers[open_depth - 1];
                        let Some((nf, cmp)) = try_close_open_self_layer(
                            live,
                            &k.instances,
                            ol,
                            frontier,
                            walk_limit,
                        ) else {
                            close_ok = false;
                            break;
                        };
                        frontier = nf;
                        proof_compared += cmp;
                        open_depth -= 1;
                        if open_depth == 0 {
                            depth0_frontier = frontier;
                            depth0_has_layers |= pending_has_layers;
                        }
                    }
                    close_ok.then_some(next_cur).flatten()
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
                || k.recs[fc].capture_slot() != 0
                || was_child.capture_slot() != 0
                || !certify::exported_inh_exact_eq(self, i, o)
            {
                break;
            }
            let (child_inst0, was_child_inst0) =
                (k.recs[fc].inst_start as usize, was_child.inst_start as usize);
            if child_inst0 != was_child_inst0 || child_inst0 < frontier || child_inst0 > walk_limit
            {
                break;
            }
            let now_self_layer = (now_shift.flags & shift::SELF_LAYER) != 0;
            let was_self_layer = (was_shift.flags & shift::SELF_LAYER) != 0;
            if now_self_layer || was_self_layer {
                if !now_self_layer
                    || !was_self_layer
                    || open_depth >= MAX_SPINE_SELF_LAYERS
                    || now.inst_end(&k.rec_extras) != was.inst_end(&k.prev_rec_extras)
                    || (now.inst_end(&k.rec_extras) as usize) > walk_limit
                {
                    break;
                }
                let Some((opened_layers, cmp)) = self.self_layer_descent_ok(i, o, fc, tree_order)
                else {
                    break;
                };
                open_layers[open_depth] = OpenSelfLayer {
                    node: i,
                    node_end: end,
                    opened_layers,
                    now_end_inst: now.inst_end(&k.rec_extras) as usize,
                    was_end_inst: was.inst_end(&k.prev_rec_extras) as usize,
                };
                open_depth += 1;
                proof_compared += cmp;
                pending_has_layers = true;
                verified_parent = Some(i);
                frontier = child_inst0;
                cur = Some(fc);
                continue;
            }
            let own_len = child_inst0 - frontier;
            if own_len > MAX_ANCESTOR_BOX_INSTANCES {
                break;
            }
            if own_len > 0 {
                let (Some(cur_own), Some(prev_own)) = (
                    live.get(frontier..child_inst0),
                    k.instances.get(frontier..child_inst0),
                ) else {
                    break;
                };
                if certify::has_layer_or_effect_inst(cur_own)
                    || certify::has_layer_or_effect_inst(prev_own)
                {
                    break;
                }
                proof_compared += own_len as u64;
                if !crate::render::upload::same(cur_own, prev_own) {
                    break;
                }
            }
            verified_parent = Some(i);
            frontier = child_inst0;
            if open_depth == 0 {
                depth0_frontier = frontier;
                depth0_has_layers |= pending_has_layers;
            }
            cur = Some(fc);
        }

        (depth0_frontier, proof_compared, depth0_has_layers)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildUploadPrefixRetainedCoreExt {
    fn record_active_retained_upload_sig(&mut self, bridge: &PresentBridge, frame: &PresentedFrame);
    fn clear_active_retained_upload_sig(&mut self);
    fn record_retained_upload_prefix_baseline(&mut self);
    fn compute_retained_certified_upload_prefix(&self) -> spans::CertifiedUploadRanges;
    fn certify_prefix_spine(&self, n: usize, tree_order: bool, walk_limit: usize, live: &[Instance]) -> (usize, u64, bool);
}
