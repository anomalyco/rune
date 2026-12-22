//! Prefix and suffix `PaintKeep` certification walk, parent-memoized inherited-state equality,
//! and unshifted keep-copy validation.

#![forbid(unsafe_code)]
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use super::*;

/// Maximum pre-child box instances compared on an open ancestor container along the root-to-dirty
/// spine (for example a window root's `.fill(bg)` background quad).
const MAX_ANCESTOR_BOX_INSTANCES: usize = 8;

/// Maximum trailing non-retained or lifted tail instances compared directly when certifying a
/// same-length upload suffix.
pub(super) const MAX_DIRECT_SUFFIX_COMPARE: usize = 256;

/// Returns the Pass-0 base-stream end index when root `0` spans the full tree without capture,
/// or `Some(0)` when root `0` itself is lifted.
#[inline]
pub(super) fn pass0_inst_end(rt: &RuntimeCore, n: usize, tree_order: bool) -> Option<usize> {
    let k = rt.paint.keep.or_init();
    let root_slot = rt.tree.root_slot()?;
    let (root, node) = (k.recs.get(root_slot)?, rt.tree.node(root_slot));
    if node.vis_flags.raise() || (tree_order && rt.paint.is_lifted_anchor(root_slot)) {
        return Some(0);
    }
    (root.subtree_len as usize == n && root.capture_slot() == 0 && root.inst_start == 0)
        .then_some(root.inst_end(&k.rec_extras) as usize)
}

/// Captures the completed build's Pass-0 base-stream end index while `tree.nodes` and `keep.recs`
/// belong to the same frame, returning `None` when recording is off or layout is ambiguous.
#[inline]
pub(super) fn active_pass0_inst_end(rt: &RuntimeCore) -> Option<usize> {
    let (k, n) = (rt.paint.keep.or_init(), rt.tree.live_len());
    if !k.recording || n == 0 || k.recs.len() != n { return None; }
    let tree_order = rt.paint.fast.get().is_some_and(|fast| fast.last_build_tree_order);
    let base_len = rt.paint.present.as_deref().filter(|b| b.has_base_stream())
        .map_or(rt.instances.len(), |b| b.base_instances.len());
    pass0_inst_end(rt, n, tree_order).filter(|&end| end <= base_len)
}

#[inline]
fn f32_slice_bits_eq(a: &[f32], b: &[f32]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

#[inline]
fn inh_scalars(h: &Inh) -> [f32; 3] {
    [h.opacity, h.dx, h.dy]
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
#[doc(hidden)] pub fn exported_inh_exact_eq(rt: &RuntimeCore, i: usize, o: usize) -> bool {
    #[cfg(any(test, feature = "test-helpers"))]
    {
        let calls = &rt.paint.fast.or_init().upload_prefix.inh_eq_calls;
        calls.set(calls.get() + 1);
    }
    let k = rt.paint.keep.or_init();
    let (Some(cur), Some(prev)) = (rt.paint.inh_scratch.get(i), k.inh.get(o)) else {
        return false;
    };
    if cur.scale_motion != prev.scale_motion
        || cur.flags != prev.flags
        || !f32_slice_bits_eq(&inh_scalars(cur), &inh_scalars(prev))
        || !f32_slice_bits_eq(&cur.rigid, &prev.rigid)
        || ((cur.mod_id != 0 || prev.mod_id != 0)
            && !rt.paint.inh_mod_of(cur).eq_bits(k.prev_inh_mod_of(prev)))
    {
        return false;
    }
    if cur.clip_id != inh::CLIP_DEFAULT || prev.clip_id != inh::CLIP_DEFAULT {
        let cc = rt.paint.inh_clips_of(cur);
        let pc = k.prev_inh_clips_of(prev);
        if !f32_slice_bits_eq(&cc.0, &pc.0) || !f32_slice_bits_eq(&cc.1, &pc.1) {
            return false;
        }
    }
    // When both handles are `0` (`InhCold::DEFAULT`), every field already matched bit-for-bit above.
    // Otherwise `eq_sans_clip_spill` compares every non-`clip_spill` field bit-for-bit, which
    // already implies identical `inh_keys` without rehashing either side.
    if cur.cold != 0 || prev.cold != 0 {
        let (cur_cold, prev_cold) = (rt.paint.inh_cold_of(cur), prev_inh_cold_of(k, prev));
        if !cur_cold.eq_sans_clip_spill(prev_cold)
            || (cur_cold.snap_layer != 0 && rt.paint.pixel_snap.get().is_none_or(|snap| !snap.layer_steady(cur_cold.snap_layer)))
        {
            return false;
        }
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
#[doc(hidden)] pub fn has_layer_or_effect_inst(slice: &[Instance]) -> bool {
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

impl PaintBuildUploadPrefixCertifyCoreExt for RuntimeCore {
    fn compute_certified_upload_prefix(&self) -> spans::CertifiedUploadRanges {
        let Some(fast) = self.paint.fast.get() else {
            return spans::CertifiedUploadRanges::EMPTY;
        };
        let t = &fast.upload_prefix;
        let k = self.paint.keep.or_init();
        let tree_order = fast.last_build_tree_order;
        if t.prev_stream_gen == 0
            || k.unshifted_kept == 0
            || self.instances.len() < MIN_UPLOAD_PREFIX_INSTANCES
            || k.instances.len() < MIN_UPLOAD_PREFIX_INSTANCES
            || !k.on
            || !k.recording
            || k.off_once
            || k.instances.len() != t.prev_len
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

        let n = self.tree.live_len();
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

        #[cfg(any(test, feature = "test-helpers"))]
        t.cert_scans.set(t.cert_scans.get() + 1);

        let (custom_limit_raw, custom_suffix_floor) =
            self.custom_layer_draw_bounds(self.instances.len().min(k.instances.len()));
        let custom_limit = custom_limit_raw.min(t.prev_loop_dirty_min);
        let (frontier, mut proof_compared, mut prefix_has_layers) =
            self.certify_prefix_spine(n, tree_order, custom_limit, &self.instances);

        let total_len = self.instances.len();
        let shared_len = total_len.min(k.instances.len());
        let suffix_floor = frontier
            .max(custom_suffix_floor)
            .max(t.prev_loop_dirty_max_end);
        let max_possible_suffix = total_len.saturating_sub(suffix_floor);
        let (suffix_len, suffix_has_layers) = if total_len == k.instances.len()
            && max_possible_suffix > 0
        {
            self.compute_certified_upload_suffix_in(
                n,
                tree_order,
                suffix_floor,
                total_len,
                &mut proof_compared,
            )
        } else {
            (0, false)
        };
        prefix_has_layers |= suffix_has_layers;

        let suffix_start = total_len - suffix_len;
        let interior_cap = if k.has_lifted {
            pass0_inst_end(self, n, tree_order).unwrap_or(0).min(shared_len)
        } else {
            shared_len
        };
        let win_end = suffix_start.min(interior_cap);
        let (clean_spans, span_count, interior_has_layers) = self.collect_interior_clean_spans(
            n,
            tree_order,
            frontier,
            win_end,
            (custom_limit_raw, custom_suffix_floor),
            (t.prev_loop_dirty_min, t.prev_loop_dirty_max_end),
            &mut proof_compared,
        );
        prefix_has_layers |= interior_has_layers;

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
            if ranges.prefix_len > 0 {
                debug_assert_certified_slice(
                    "prefix",
                    &self.instances,
                    &k.instances,
                    0,
                    ranges.prefix_len,
                    Some(ranges.prefix_has_layers),
                );
            }
            for &sp in &ranges.clean_spans[..ranges.span_count as usize] {
                debug_assert!(
                    (sp.start as usize) >= ranges.prefix_len
                        && (sp.end as usize) <= suffix_start.min(shared_len)
                        && sp.start < sp.end,
                    "clean span {:?} out of bounds (prefix={}, suffix={}, len={})",
                    sp,
                    ranges.prefix_len,
                    ranges.suffix_len,
                    total_len
                );
                debug_assert_certified_slice(
                    "clean_span",
                    &self.instances,
                    &k.instances,
                    sp.start as usize,
                    sp.end as usize,
                    Some(ranges.prefix_has_layers),
                );
            }
            if ranges.suffix_len > 0 {
                debug_assert_eq!(total_len, k.instances.len());
                debug_assert!(ranges.prefix_len + ranges.suffix_len <= total_len);
                debug_assert_certified_slice(
                    "suffix",
                    &self.instances,
                    &k.instances,
                    total_len - ranges.suffix_len,
                    total_len,
                    None,
                );
            }
        }

        ranges
    }


    fn compute_certified_upload_suffix_in(
        &self,
        n: usize,
        tree_order: bool,
        suffix_floor: usize,
        base_len: usize,
        proof_compared: &mut u64,
    ) -> (usize, bool) {
        let k = self.paint.keep.or_init();
        if base_len != k.instances.len() || suffix_floor >= base_len {
            return (0, false);
        }
        let live = self
            .paint
            .present
            .as_deref()
            .filter(|b| b.has_base_stream())
            .map_or(self.instances.as_slice(), |b| b.base_instances.as_slice());
        let (mut suffix_frontier, mut suffix_has_layers) = (base_len, false);
        if k.has_lifted {
            let prev_pass0 = self.paint.fast.get().and_then(|f| f.upload_prefix.prev_pass0_inst_end);
            let Some(pass0_end) = pass0_inst_end(self, n, tree_order) else { return (0, false); };
            if prev_pass0 != Some(pass0_end)
                || pass0_end > base_len
                || live.len() != base_len
                || base_len - pass0_end > MAX_DIRECT_SUFFIX_COMPARE
            {
                return (0, false);
            }
            let lifted_start = pass0_end.max(suffix_floor);
            let lifted_len = base_len - lifted_start;
            if lifted_len > 0 {
                let cur_lifted = &live[lifted_start..base_len];
                let (hl_c, he_c, bal_c) = spans::classify_layer_and_effect(cur_lifted);
                if he_c || !bal_c { return (0, false); }
                *proof_compared += lifted_len as u64;
                if !crate::render::upload::same(cur_lifted, &k.instances[lifted_start..base_len]) {
                    return (0, false);
                }
                (suffix_frontier, suffix_has_layers) = (lifted_start, hl_c);
            }
        }
        let mut parent: Option<usize> = None;
        let mut first_child = self.first_paint_child(tree_order, None, n);

        for _ in 0..n {
            if suffix_frontier <= suffix_floor {
                break;
            }
            let parent_end = parent.map_or(n, |p| k.recs[p].end_from(p));
            let mut child = first_child;
            let (mut last_dirty, mut tail_ok_start, mut tail_ok_end, mut tail_has_layers, mut sib_steps) =
                (None, None, 0usize, false, 0usize);

            while let Some(c) = child {
                if sib_steps >= n {
                    return (base_len - suffix_frontier, suffix_has_layers);
                }
                sib_steps += 1;
                let now = k.recs[c];
                let now_inst = now.inst(&k.rec_extras);
                let end = now.end_from(c);
                let next_child = self.next_paint_sibling(tree_order, c, end, parent_end);
                if k.has_lifted
                    && (self.tree.node(c).vis_flags.raise()
                        || (tree_order && self.paint.is_lifted_anchor(c)))
                {
                    child = next_child;
                    continue;
                }
                let bounds_ok = (now_inst[0] as usize) >= suffix_floor
                    && (now_inst[1] as usize) <= suffix_frontier
                    && tail_ok_start.is_none_or(|_| (now_inst[0] as usize) == tail_ok_end)
                    && !(self.tree.has_above && self.tree.node(c).above.is_some())
                    && end > c
                    && end <= n
                    && k.old[c] != NONE;
                let mut child_has_layers = (k.shift[c].flags & shift::HAS_LAYER) != 0;
                let clean = bounds_ok
                    && (self.subtree_is_unshifted_keep_copy(c, k.old[c], suffix_frontier)
                        || self.clean_self_layer_sibling(
                            c,
                            k.old[c] as usize,
                            n,
                            tree_order,
                            live,
                            proof_compared,
                            &mut child_has_layers,
                        ));
                if clean {
                    if tail_ok_start.is_none() {
                        tail_ok_start = Some(now_inst[0] as usize);
                    }
                    tail_ok_end = now_inst[1] as usize;
                    tail_has_layers |= child_has_layers;
                } else {
                    (last_dirty, tail_ok_start, tail_ok_end, tail_has_layers) =
                        (Some(c), None, 0, false);
                }
                child = next_child;
            }

            if let Some(ts) = tail_ok_start {
                if tail_ok_end != suffix_frontier {
                    break;
                }
                suffix_frontier = ts;
                suffix_has_layers |= tail_has_layers;
            }
            let Some(d) = last_dirty else {
                break;
            };
            if suffix_frontier <= suffix_floor
                || (self.tree.has_above && self.tree.node(d).above.is_some())
            {
                break;
            }
            let Some(next_first_child) = self.first_paint_child(tree_order, Some(d), n) else {
                break;
            };
            let do_raw = k.old[d];
            if do_raw == NONE {
                break;
            }
            let do_idx = do_raw as usize;
            let (Some(&was_d), Some(&was_d_shift)) = (k.prev.get(do_idx), k.prev_shift.get(do_idx))
            else {
                break;
            };
            if k.recs[d].capture_slot() != 0
                || was_d.capture_slot() != 0
                || (k.recs[d].inst_end(&k.rec_extras) as usize) != suffix_frontier
                || (was_d.inst_end(&k.prev_rec_extras) as usize) != suffix_frontier
                || (k.shift[d].flags & shift::SELF_LAYER) != 0
                || (was_d_shift.flags & shift::SELF_LAYER) != 0
                || !exported_inh_exact_eq(self, d, do_idx)
            {
                break;
            }
            parent = Some(d);
            first_child = Some(next_first_child);
        }

        (base_len - suffix_frontier, suffix_has_layers)
    }

    #[allow(clippy::too_many_arguments)]
    fn clean_self_layer_sibling(
        &self,
        c: usize,
        co: usize,
        n: usize,
        tree_order: bool,
        live: &[Instance],
        proof_compared: &mut u64,
        has_layers: &mut bool,
    ) -> bool {
        let k = self.paint.keep.or_init();
        let (Some(&was), Some(&was_shift)) = (k.prev.get(co), k.prev_shift.get(co)) else {
            return false;
        };
        let now = k.recs[c];
        let now_inst = now.inst(&k.rec_extras);
        if now.capture_slot() != 0
            || was.capture_slot() != 0
            || (k.shift[c].flags & shift::SELF_LAYER) == 0
            || (was_shift.flags & shift::SELF_LAYER) == 0
            || now_inst != was.inst(&k.prev_rec_extras)
            || !exported_inh_exact_eq(self, c, co)
        {
            return false;
        }
        let Some(fc) = self.first_paint_child(tree_order, Some(c), n) else {
            return false;
        };
        let Some((opened_layers, open_cmp)) = self.self_layer_descent_ok(c, co, fc, tree_order)
        else {
            return false;
        };
        let now_end = now_inst[1] as usize;
        let child_limit = now_end.saturating_sub(opened_layers);
        let mut pos = k.recs[fc].inst_start as usize;
        let parent_end = now.end_from(c);
        let mut ch = Some(fc);
        let mut steps = 0usize;
        while let Some(u) = ch {
            if steps >= n {
                return false;
            }
            steps += 1;
            let rec = k.recs[u];
            let rec_inst = rec.inst(&k.rec_extras);
            let u_end = rec.end_from(u);
            if (rec_inst[0] as usize) != pos
                || (self.tree.has_above && self.tree.node(u).above.is_some())
                || k.old[u] == NONE
                || !self.subtree_is_unshifted_keep_copy(u, k.old[u], child_limit)
            {
                return false;
            }
            pos = rec_inst[1] as usize;
            ch = self.next_paint_sibling(tree_order, u, u_end, parent_end);
        }
        if pos != child_limit {
            return false;
        }
        let (Some(cur_close), Some(prev_close)) = (
            live.get(child_limit..now_end),
            k.instances.get(child_limit..now_end),
        ) else {
            return false;
        };
        if !crate::render::upload::same(cur_close, prev_close) {
            return false;
        }
        *proof_compared += open_cmp + opened_layers as u64;
        *has_layers = true;
        true
    }

    /// Whether `SELF_LAYER` container node `i` (previously `o`) is a balanced, pointwise in-place
    /// layer scope whose opening `Kind::Layer` slice matches `k.instances` bit-for-bit, allowing
    /// interior span certification to descend into its children.
    ///
    /// Fails closed on unbalanced `Kind::Layer`/`Kind::LayerEnd`, non-in-place blur/turn/transform
    /// or custom shader/mask layers, `Effect`/`BackdropBlur`, or mismatched opening bytes.
    fn self_layer_descent_ok(
        &self,
        i: usize,
        o: usize,
        first_child: usize,
        tree_order: bool,
    ) -> Option<(usize, u64)> {
        let k = self.paint.keep.or_init();
        let live = self
            .paint
            .present
            .as_deref()
            .filter(|b| b.has_base_stream())
            .map_or(self.instances.as_slice(), |b| b.base_instances.as_slice());
        let (now, was) = (k.recs[i], k.prev[o]);
        let (now_inst, was_inst) = (now.inst(&k.rec_extras), was.inst(&k.prev_rec_extras));
        let (open_start, was_open_start) = (now_inst[0] as usize, was_inst[0] as usize);
        let (now_end, was_end) = (now_inst[1] as usize, was_inst[1] as usize);
        let child_inst0 = k.recs[first_child].inst_start as usize;
        if open_start != was_open_start
            || child_inst0 <= open_start
            || child_inst0 > now_end
            || now_end > live.len()
            || was_end > k.instances.len()
            || child_inst0 > was_end
        {
            return None;
        }
        // Confirm `o`'s first child in the previous frame also started at `child_inst0`, so `was`
        // could not have opened extra `Kind::Layer` markers past `open_start..child_inst0`.
        let prev_first_child_ok = if k.old[first_child] != NONE {
            let co = k.old[first_child] as usize;
            k.prev.get(co).is_some_and(|wfc| {
                wfc.parent_slot == o as u32 && wfc.inst_start as usize == child_inst0
            })
        } else if !tree_order {
            let fc = k.prev_topo.get(o).map_or(o + 1, |t| t.first_child as usize);
            fc != NONE as usize && k.prev.get(fc).is_some_and(|wfc| wfc.parent_slot == o as u32 && wfc.inst_start as usize == child_inst0)
        } else {
            false
        };
        if !prev_first_child_ok {
            return None;
        }
        let open_len = child_inst0 - open_start;
        if open_len > MAX_ANCESTOR_BOX_INSTANCES {
            return None;
        }
        let cur_open = &live[open_start..child_inst0];
        let prev_open = &k.instances[open_start..child_inst0];
        let mut opened_layers = 0usize;
        for inst in cur_open {
            match inst.kind() {
                Some(crate::render::Kind::Layer) => {
                    if !inst.params[2].is_finite()
                        || inst.params[2] > 0.0
                        || inst.border[1] != 0.0
                        || inst.is_affine_layer()
                        || inst.is_perspective_layer()
                        || !(inst.params[3] == 0.0
                            || inst.params[3] == 1.0
                            || inst.params[3] == crate::render::LAYER_FADE_STOPS_PARAM)
                    {
                        return None;
                    }
                    opened_layers += 1;
                }
                Some(
                    crate::render::Kind::LayerEnd
                    | crate::render::Kind::Effect
                    | crate::render::Kind::BackdropBlur,
                )
                | None => return None,
                Some(_) => {}
            }
        }
        if opened_layers == 0
            || now_end.saturating_sub(child_inst0) < opened_layers
            || was_end.saturating_sub(child_inst0) < opened_layers
        {
            return None;
        }
        if !live[now_end - opened_layers..now_end]
            .iter()
            .all(|q| q.kind() == Some(crate::render::Kind::LayerEnd))
            || !k.instances[was_end - opened_layers..was_end]
                .iter()
                .all(|q| q.kind() == Some(crate::render::Kind::LayerEnd))
        {
            return None;
        }
        if !crate::render::upload::same(cur_open, prev_open) {
            return None;
        }
        Some((opened_layers, open_len as u64))
    }

    fn subtree_is_unshifted_keep_copy(
        &self,
        i: usize,
        o_raw: u32,
        max_inst: usize,
    ) -> bool {
        let k = self.paint.keep.or_init();
        let now = k.recs[i];
        #[cfg(debug_assertions)]
        let copied_ok = if k.force_copy {
            now.kept_copy()
        } else {
            k.verify.get(i).copied() == Some(o_raw)
                && k.verify_shift.get(i).copied().flatten().is_none()
        };
        #[cfg(not(debug_assertions))]
        let copied_ok = now.kept_copy();
        if !copied_ok || !now.keep() || now.capture_slot() != 0 {
            return false;
        }

        let o = o_raw as usize;
        let (Some(&was), Some(&was_shift)) = (k.prev.get(o), k.prev_shift.get(o)) else {
            return false;
        };
        let now_shift = k.shift[i];
        let (now_inst, was_inst) = (now.inst(&k.rec_extras), was.inst(&k.prev_rec_extras));
        let (end, was_end) = (now.end_from(i), was.end_from(o));
        if now.subtree_len == 0
            || end > self.tree.live_len()
            || was.subtree_len != now.subtree_len
            || was_end > k.prev.len()
            || !k.scan_flag(i, SCAN_CLEAN)
            || (k.has_lifted && k.scan_flag(i, SCAN_LIFTED_EXCL))
            || !was.keep()
            || was.capture_slot() != 0
            || now.id != was.id
            || now.epoch != was.epoch
            || now.own != was.own
            || now.inh != was.inh
            || now_inst != was_inst
            || now_inst[1] < now_inst[0]
            || (now_inst[1] as usize) > max_inst
            || (now_shift.flags & shift::HAS_LAYER) != (was_shift.flags & shift::HAS_LAYER)
            || (now_shift.flags & shift::HAS_OUTLINE_GLYPH)
                != (was_shift.flags & shift::HAS_OUTLINE_GLYPH)
            || now_shift.inh_base != was_shift.inh_base
            || !f32_slice_bits_eq(&k.origin_of(now_shift), &k.prev_origin_of(was_shift))
        {
            return false;
        }
        if (was_shift.flags & shift::HAS_OUTLINE_GLYPH) != 0 {
            let pcold = self.tree.node(i).parent().map_or(&InhCold::DEFAULT, |p| {
                self.paint.inh_cold_of(&self.paint.inh_scratch[p])
            });
            if !(pcold.rigid_gliding[0] || pcold.rigid_gliding[1]) || pcold.rigid_corr != [0.0; 2] {
                return false;
            }
        }

        if ((now.range_mask | was.range_mask) & RANGE_PAGES) != 0 {
            let (now_pr, was_pr) = (now.pages(&k.rec_extras), was.pages(&k.prev_rec_extras));
            if k.pages.get(now_pr[0] as usize..now_pr[1] as usize)
                != k.prev_pages.get(was_pr[0] as usize..was_pr[1] as usize)
            {
                return false;
            }
        }
        if ((now.range_mask | was.range_mask) & RANGE_IMAGES) != 0 {
            let (now_ir, was_ir) = (now.images(&k.rec_extras), was.images(&k.prev_rec_extras));
            if k.images.get(now_ir[0] as usize..now_ir[1] as usize)
                != k.prev_images.get(was_ir[0] as usize..was_ir[1] as usize)
            {
                return false;
            }
        }
        self.kept_dot_cycles_unchanged(i, end, o, was_end)
    }

    fn kept_dot_cycles_unchanged(&self, i: usize, end: usize, o: usize, was_end: usize) -> bool {
        let k = self.paint.keep.or_init();
        if k.prev_dot_cycles.is_empty() && k.dot_cycles.is_empty() {
            return true;
        }
        let mut prev_it = k
            .prev_dot_cycles
            .iter()
            .filter(|kd| kd.node >= o && kd.node < was_end);
        let mut now_it = k
            .dot_cycles
            .iter()
            .filter(|kd| kd.node >= i && kd.node < end);
        loop {
            match (prev_it.next(), now_it.next()) {
                (None, None) => return true,
                (Some(prev_kd), Some(now_kd)) => {
                    if now_kd.node != i + (prev_kd.node - o) {
                        return false;
                    }
                    match (&prev_kd.kind, &now_kd.kind) {
                        (
                            cycle::dot_cycle::KeptDotKind::Gpu(prev_g),
                            cycle::dot_cycle::KeptDotKind::Gpu(now_g),
                        ) => {
                            if !prev_g.slot.same_painted_sample(
                                &now_g.slot,
                                self.clock,
                                self.reduced_motion,
                            ) {
                                return false;
                            }
                        }
                        (
                            cycle::dot_cycle::KeptDotKind::Ca(prev_c),
                            cycle::dot_cycle::KeptDotKind::Ca(now_c),
                        ) => {
                            if prev_c.after_instance != now_c.after_instance {
                                return false;
                            }
                        }
                        _ => return false,
                    }
                }
                _ => return false,
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildUploadPrefixCertifyCoreExt {
    fn compute_certified_upload_prefix(&self) -> spans::CertifiedUploadRanges;
    fn compute_certified_upload_suffix_in(&self, n: usize, tree_order: bool, suffix_floor: usize, base_len: usize, proof_compared: &mut u64) -> (usize, bool);
    fn clean_self_layer_sibling(&self, c: usize, co: usize, n: usize, tree_order: bool, live: &[Instance], proof_compared: &mut u64, has_layers: &mut bool) -> bool;
    fn self_layer_descent_ok(&self, i: usize, o: usize, first_child: usize, tree_order: bool) -> Option<(usize, u64)>;
    fn subtree_is_unshifted_keep_copy(&self, i: usize, o_raw: u32, max_inst: usize) -> bool;
    fn kept_dot_cycles_unchanged(&self, i: usize, end: usize, o: usize, was_end: usize) -> bool;
}
