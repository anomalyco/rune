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

use crate::render::Kind;

use super::*;
use crate::present::{
    CompositingMode, FrameId, LayerContentKey, PresentBridge, PresentedFrame, RetainedLayerId,
    sample_translation_px,
};

/// Maximum pre-child box instances compared on an open ancestor container along the root-to-dirty
/// spine (matching `certify.rs`).
const MAX_ANCESTOR_BOX_INSTANCES: usize = 8;

/// Maximum trailing non-retained base suffix instances compared directly after a reused single
/// stationary retained layer to certify `[0..total)`.
const MAX_DIRECT_SUFFIX_COMPARE: usize = 256;

/// Snapshot of a single stationary `Direct` retained layer from the previous frame's composited
/// stream, used to advance certified upload prefixes past an unchanged reused layer.
#[derive(Clone, Copy)]
pub(super) struct PrevSingleRetainedLayer {
    frame_id: FrameId,
    layer_id: RetainedLayerId,
    content_key: LayerContentKey,
    content_hash: u64,
    z_slot: usize,
    inserted: usize,
    outer_clip_bits: [u32; 4],
    dx_bits: u32,
    dy_bits: u32,
    has_layers: bool,
    has_effects: bool,
}

/// Snapshot of the previous frame's composited retained layout captured right before
/// `PresentBridge::begin_paint` swaps `base_instances` back into `RuntimeCore::instances`.
#[derive(Clone, Copy)]
pub(super) struct PrevRetainedUpload {
    pub(super) comp_len: usize,
    pub(super) base_len: usize,
    pub(super) first_z_slot: usize,
    pub(super) single: Option<PrevSingleRetainedLayer>,
}

#[inline]
fn classify_layer_and_effect(slice: &[Instance]) -> (bool, bool, bool) {
    let mut depth = 0i32;
    let mut has_layer = false;
    let mut has_effect = false;
    for inst in slice {
        match inst.kind() {
            Some(Kind::Layer) => {
                depth += 1;
                has_layer = true;
            }
            Some(Kind::LayerEnd) => {
                depth -= 1;
                if depth < 0 {
                    return (true, true, false);
                }
            }
            Some(Kind::Effect | Kind::BackdropBlur) => {
                has_effect = true;
            }
            _ => {}
        }
    }
    (has_layer, has_effect, depth == 0)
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
    if sample.compositing != CompositingMode::Direct
        || !sample.is_visible()
        || sample.has_active_motion
    {
        return None;
    }
    let outer_clip =
        rune_present::composite::sample_outer_clip_px(sample, frame.viewport, frame.dpi_scale)?;
    let (dx_px, dy_px) = sample_translation_px(sample, content, frame.dpi_scale);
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
        dx_bits: dx_px.to_bits(),
        dy_bits: dy_px.to_bits(),
        has_layers,
        has_effects,
    })
}

impl RuntimeCore {
    /// Captures the atomic CPU-composited single retained-layer signature from the exact `frame`
    /// just spliced into `self.instances` (never re-querying a racy `ThreadedPresenter` frame).
    #[inline]
    pub(in crate::runtime::paint) fn record_active_retained_upload_sig(
        &mut self,
        bridge: &PresentBridge,
        frame: &PresentedFrame,
    ) {
        self.paint.fast.upload_prefix.active_retained_single =
            single_retained_sig_for_frame(bridge, frame, &self.instances);
    }

    /// Clears the active retained-layer upload signature when no retained layer was composited.
    #[inline]
    pub(in crate::runtime::paint) fn clear_active_retained_upload_sig(&mut self) {
        self.paint.fast.upload_prefix.active_retained_single = None;
    }

    /// Snapshots the previous frame's composited retained-layer geometry into
    /// `UploadPrefixTracker` right before `PresentBridge::begin_paint` swaps `base_instances`
    /// back into `self.instances`.
    #[inline]
    pub(in crate::runtime::paint) fn record_retained_upload_prefix_baseline(&mut self) {
        let active_sig = self.paint.fast.upload_prefix.active_retained_single.take();
        let Some(bridge) = self.paint.present.as_deref() else {
            self.paint.fast.upload_prefix.retained_prev = None;
            return;
        };
        if !bridge.has_base_stream() {
            self.paint.fast.upload_prefix.retained_prev = None;
            return;
        }
        if bridge.is_manual_active() || bridge.has_uncomposited_frame() {
            self.paint.fast.invalidate_upload_prefix();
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
        self.paint.fast.upload_prefix.retained_prev = Some(PrevRetainedUpload {
            comp_len: self.instances.len(),
            base_len: bridge.base_instances.len(),
            first_z_slot,
            single,
        });
    }

    /// Certifies the unshifted `[0..z_slot)` base prefix (and advances past an unchanged reused
    /// single stationary `Direct` layer, up to `[0..total)` when the trailing base suffix is also
    /// unchanged) while a stationary retained layer is mounted.
    pub(super) fn compute_retained_certified_upload_prefix(&self) -> spans::CertifiedUploadRanges {
        let t = &self.paint.fast.upload_prefix;
        let k = &self.paint.keep;
        let tree_order = self.paint.fast.last_build_tree_order;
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

        #[cfg(test)]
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

        let (custom_limit_raw, _) =
            self.custom_layer_draw_bounds(self.instances.len().min(t.prev_len));
        let custom_limit = custom_limit_raw.min(t.prev_loop_dirty_min);
        let walk_limit = base_prefix_cap.min(custom_limit);

        let is_lifted_root = |idx: usize| -> bool {
            self.tree.nodes[idx].vis_flags.raise()
                || (tree_order && self.paint.is_lifted_anchor(idx))
        };

        let (mut frontier, mut proof_compared, mut prefix_has_layers) = (0usize, 0u64, false);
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
            if now.capture_slot != 0
                || was.capture_slot != 0
                || now.inst[0] as usize != frontier
                || was.inst[0] as usize != frontier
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
                || k.recs[fc].capture_slot != 0
                || was_child.capture_slot != 0
                || (now_shift.flags & shift::SELF_LAYER) != 0
                || (was_shift.flags & shift::SELF_LAYER) != 0
                || !certify::exported_inh_exact_eq(self, i, o)
            {
                break;
            }
            let (child_inst0, was_child_inst0) =
                (k.recs[fc].inst[0] as usize, was_child.inst[0] as usize);
            if child_inst0 != was_child_inst0 || child_inst0 < frontier || child_inst0 > walk_limit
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
                let (hl_c, he_c, _) = classify_layer_and_effect(cur_own);
                let (hl_p, he_p, _) = classify_layer_and_effect(prev_own);
                if hl_c || he_c || hl_p || he_p {
                    break;
                }
                proof_compared += own_len as u64;
                if !crate::render::upload::same(cur_own, prev_own) {
                    break;
                }
            }
            verified_parent = Some(i);
            frontier = child_inst0;
            cur = Some(fc);
        }

        // If the entire base prefix `[0..z_slot)` is clean and the single stationary `Direct`
        // retained layer at `z_slot` reused its `Arc<Vec<Instance>>` (`key` match) with an
        // identical sampled pose/clip, advance `frontier` past the entire retained slice (and
        // across any small unchanged trailing base suffix up to `[0..total)`).
        if let Some(prev) = t.retained_prev
            && let Some(prev_s) = prev.single
            && frontier == prev_s.z_slot
            && let Some(cur_s) = t.active_retained_single
            && bridge.last_composited_frame_id() == Some(cur_s.frame_id)
            && cur_s.layer_id == prev_s.layer_id
            && cur_s.content_key == prev_s.content_key
            && cur_s.content_hash == prev_s.content_hash
            && cur_s.z_slot == prev_s.z_slot
            && cur_s.inserted == prev_s.inserted
            && cur_s.outer_clip_bits == prev_s.outer_clip_bits
            && cur_s.dx_bits == prev_s.dx_bits
            && cur_s.dy_bits == prev_s.dy_bits
            && !cur_s.has_effects
            && !prev_s.has_effects
            && cur_s.z_slot.saturating_add(cur_s.inserted) <= custom_limit
        {
            frontier = cur_s.z_slot + cur_s.inserted;
            prefix_has_layers |= cur_s.has_layers;

            let total_len = self.instances.len();
            let base_tail_start = cur_s.z_slot;
            let tail_len = bridge.base_instances.len().saturating_sub(base_tail_start);
            if total_len == prev.comp_len
                && bridge.base_instances.len() == prev.base_len
                && total_len <= custom_limit
                && tail_len > 0
                && tail_len <= MAX_DIRECT_SUFFIX_COMPARE
                && base_tail_start + tail_len <= k.instances.len()
            {
                let cur_tail = &bridge.base_instances[base_tail_start..];
                let prev_tail = &k.instances[base_tail_start..];
                let (hl_c, he_c, bal_c) = classify_layer_and_effect(cur_tail);
                let (_, he_p, bal_p) = classify_layer_and_effect(prev_tail);
                if !he_c && !he_p && bal_c && bal_p {
                    proof_compared += tail_len as u64;
                    if crate::render::upload::same(cur_tail, prev_tail) {
                        frontier = total_len;
                        prefix_has_layers |= hl_c;
                    }
                }
            }
        }

        if frontier < MIN_UPLOAD_PREFIX_INSTANCES {
            return spans::CertifiedUploadRanges {
                proof_compared,
                ..spans::CertifiedUploadRanges::EMPTY
            };
        }

        #[cfg(debug_assertions)]
        {
            let (saw_layer, saw_effect, balanced) =
                classify_layer_and_effect(&self.instances[..frontier]);
            debug_assert!(
                balanced && !saw_effect,
                "retained certified upload prefix [0..{frontier}) unbalanced or had effect"
            );
            debug_assert!(
                !saw_layer || prefix_has_layers,
                "retained certified upload prefix [0..{frontier}) missing prefix_has_layers"
            );
        }

        spans::CertifiedUploadRanges {
            prefix_len: frontier,
            proof_compared,
            prefix_has_layers,
            ..spans::CertifiedUploadRanges::EMPTY
        }
    }
}
