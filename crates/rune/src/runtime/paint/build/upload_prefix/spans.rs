//! Interior same-offset clean-span certification for `UploadPrefixProof` (`>= 32` instances).
//!
//! When the leading prefix walk stops at an early dirty node (such as a ticking `TabStrip`
//! `DotCycle` spinner or a rounded/isolated `SELF_LAYER` container) and the trailing suffix
//! cannot cover the rest (for example because a tail panel also mutated or the instance count
//! changed), this pass walks paint siblings inside `[win_start..win_end)` with zero heap
//! allocations — descending through balanced, byte-identical in-place `SELF_LAYER` containers —
//! to collect up to `MAX_INTERIOR_CLEAN_SPANS` (`16`) largest disjoint, sorted, non-overlapping
//! same-offset kept spans.

#![forbid(unsafe_code)]

use crate::render::upload::prefix::{
    MAX_UPLOAD_CLEAN_SPANS, PrefixExclusionRanges, UploadCleanSpan, span_disjoint_from_ranges,
};

use super::certify::exported_inh_exact_eq;
use super::*;

/// Minimum contiguous instance count required to emit an interior clean span (`32` instances).
pub(super) const MIN_CLEAN_SPAN_INSTANCES: usize = 32;

/// Maximum interior clean spans collected by the tree walk (`16` inline stack slots).
pub(super) const MAX_INTERIOR_CLEAN_SPANS: usize = MAX_UPLOAD_CLEAN_SPANS;

/// Fixed-capacity traversal stack depth (zero heap allocations).
const MAX_SPAN_WALK_DEPTH: usize = 64;

/// Upper bound on visited tree nodes during interior span discovery.
const MAX_SPAN_WALK_STEPS: usize = 4096;

/// Combined result of leading prefix, interior clean spans, and trailing suffix certification.
#[derive(Clone, Copy)]
pub(super) struct CertifiedUploadRanges {
    pub(super) prefix_len: usize,
    pub(super) suffix_len: usize,
    pub(super) clean_spans: [UploadCleanSpan; MAX_UPLOAD_CLEAN_SPANS],
    pub(super) span_count: u8,
    pub(super) proof_compared: u64,
    pub(super) prefix_has_layers: bool,
}

impl CertifiedUploadRanges {
    pub(super) const EMPTY: Self = Self {
        prefix_len: 0,
        suffix_len: 0,
        clean_spans: [UploadCleanSpan::EMPTY; MAX_UPLOAD_CLEAN_SPANS],
        span_count: 0,
        proof_compared: 0,
        prefix_has_layers: false,
    };

    #[inline]
    pub(super) fn total_clean_instances(&self) -> usize {
        let interior: usize = self.clean_spans
            [..(self.span_count as usize).min(MAX_UPLOAD_CLEAN_SPANS)]
            .iter()
            .map(|s| s.len())
            .sum();
        self.prefix_len
            .saturating_add(self.suffix_len)
            .saturating_add(interior)
    }

    #[inline]
    pub(super) fn has_clean_ranges(&self) -> bool {
        self.prefix_len > 0 || self.suffix_len > 0 || self.span_count > 0
    }
}

#[derive(Clone, Copy)]
struct WalkFrame {
    node: usize,
    parent_end: usize,
    parent_old: u32,
    in_layer_depth: usize,
    layer_end_limit: usize,
}

#[inline]
fn record_best_span(
    best: &mut [(UploadCleanSpan, bool); MAX_INTERIOR_CLEAN_SPANS],
    best_len: &mut usize,
    span: UploadCleanSpan,
    has_layers: bool,
) {
    if span.len() < MIN_CLEAN_SPAN_INSTANCES {
        return;
    }
    if *best_len < MAX_INTERIOR_CLEAN_SPANS {
        best[*best_len] = (span, has_layers);
        *best_len += 1;
        return;
    }
    let mut min_idx = 0usize;
    let mut min_len = best[0].0.len();
    for (idx, &(cand, _)) in best.iter().enumerate().skip(1) {
        let len = cand.len();
        if len < min_len {
            min_idx = idx;
            min_len = len;
        }
    }
    if span.len() > min_len {
        best[min_idx] = (span, has_layers);
    }
}

#[inline]
fn flush_open_span(
    open: &mut Option<(u32, u32, bool, usize)>,
    best: &mut [(UploadCleanSpan, bool); MAX_INTERIOR_CLEAN_SPANS],
    best_len: &mut usize,
) {
    if let Some((start, end, has_layers, _)) = open.take() {
        record_best_span(best, best_len, UploadCleanSpan::new(start, end), has_layers);
    }
}

impl RuntimeCore {
    /// Collects exact sorted, disjoint `[start, end)` exclusion intervals for every custom layer
    /// draw (widened to its enclosing `SELF_LAYER` scope), failing closed on capacity overflow or
    /// lifted-root ambiguity so `collect_interior_clean_spans` admits clean spans between draws.
    fn collect_custom_draw_exclusions(&self) -> PrefixExclusionRanges {
        let mut out = PrefixExclusionRanges::EMPTY;
        let k = &self.paint.keep;
        let mut note = |idx: u32| {
            let i = idx as usize;
            if let Some((lo, hi)) = self.enclosing_layer_bounds_for_instance(i) {
                out.push(lo, hi.max(i + 1));
            } else if k.has_lifted {
                out.mark_overflow();
            } else {
                out.push(i, i + 1);
            }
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
        out.finalize();
        out
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn collect_interior_clean_spans(
        &self,
        n: usize,
        tree_order: bool,
        win_start: usize,
        win_end: usize,
        custom_bounds: (usize, usize),
        loop_dirty_bounds: (usize, usize),
        proof_compared: &mut u64,
    ) -> ([UploadCleanSpan; MAX_UPLOAD_CLEAN_SPANS], u8, bool) {
        let mut out_spans = [UploadCleanSpan::EMPTY; MAX_UPLOAD_CLEAN_SPANS];
        if win_end.saturating_sub(win_start) < MIN_CLEAN_SPAN_INSTANCES {
            return (out_spans, 0, false);
        }
        let k = &self.paint.keep;
        let Some(root_first) = self.first_paint_child(tree_order, None, n) else {
            return (out_spans, 0, false);
        };

        let custom_exclusions = self.collect_custom_draw_exclusions();
        let custom_exact = custom_exclusions.as_exact_slice();
        let (custom_lo, mut custom_hi) = custom_bounds;
        if custom_exact.is_none() && custom_hi > 0 && custom_lo < custom_hi {
            if let Some((_, hi)) = self.enclosing_layer_bounds_for_instance(custom_hi - 1) {
                custom_hi = custom_hi.max(hi);
            } else if k.has_lifted {
                custom_hi = self.instances.len();
            }
        }
        let has_custom_hull = custom_lo < custom_hi;
        let (loop_lo, loop_hi) = loop_dirty_bounds;
        let has_loop_dirty = loop_lo < loop_hi;
        let hits_excluded = |start: usize, end: usize| -> bool {
            let hits_custom = match custom_exact {
                Some(ranges) => !span_disjoint_from_ranges(ranges, start, end),
                None => has_custom_hull && start < custom_hi && end > custom_lo,
            };
            hits_custom || (has_loop_dirty && start < loop_hi && end > loop_lo)
        };
        let is_lifted_root = |idx: usize| -> bool {
            self.tree.nodes[idx].vis_flags.raise()
                || (tree_order && self.paint.is_lifted_anchor(idx))
        };

        let mut stack = [WalkFrame {
            node: 0,
            parent_end: 0,
            parent_old: NONE,
            in_layer_depth: 0,
            layer_end_limit: 0,
        }; MAX_SPAN_WALK_DEPTH];
        stack[0] = WalkFrame {
            node: root_first,
            parent_end: n,
            parent_old: NONE,
            in_layer_depth: 0,
            layer_end_limit: win_end,
        };
        let mut depth = 1usize;
        let mut best = [(UploadCleanSpan::EMPTY, false); MAX_INTERIOR_CLEAN_SPANS];
        let mut best_len = 0usize;
        let mut open: Option<(u32, u32, bool, usize)> = None;
        let mut last_accepted_end = win_start;
        let mut steps = 0usize;

        while depth > 0 && steps < MAX_SPAN_WALK_STEPS {
            steps += 1;
            let frame = stack[depth - 1];
            let i = frame.node;
            let now = k.recs[i];
            let end = now.end as usize;
            if let Some(next_sib) = self.next_paint_sibling(tree_order, i, end, frame.parent_end) {
                stack[depth - 1].node = next_sib;
            } else {
                depth -= 1;
            }

            if end <= i || end > n {
                flush_open_span(&mut open, &mut best, &mut best_len);
                continue;
            }
            let (i0, i1) = (now.inst[0] as usize, now.inst[1] as usize);
            if i1 < i0 {
                flush_open_span(&mut open, &mut best, &mut best_len);
                continue;
            }
            if i0 == i1 || i1 <= win_start || i0 >= frame.layer_end_limit {
                continue;
            }
            if (self.tree.has_above && self.tree.nodes[i].above.is_some())
                || (k.has_lifted && is_lifted_root(i))
            {
                flush_open_span(&mut open, &mut best, &mut best_len);
                continue;
            }
            let o_raw = k.old[i];
            if o_raw == NONE {
                flush_open_span(&mut open, &mut best, &mut best_len);
                continue;
            }
            let o = o_raw as usize;
            let (Some(&was), Some(&was_shift)) = (k.prev.get(o), k.prev_shift.get(o)) else {
                flush_open_span(&mut open, &mut best, &mut best_len);
                continue;
            };
            if frame.parent_old != NONE
                && (was.up == 0
                    || o < was.up as usize
                    || o - was.up as usize != frame.parent_old as usize)
            {
                flush_open_span(&mut open, &mut best, &mut best_len);
                continue;
            }

            if i0 >= last_accepted_end
                && i1 <= frame.layer_end_limit
                && !hits_excluded(i0, i1)
                && self.subtree_is_unshifted_keep_copy(i, o_raw, frame.layer_end_limit)
            {
                let span_has_layer =
                    frame.in_layer_depth > 0 || (k.shift[i].flags & shift::HAS_LAYER) != 0;
                if let Some((os, oe, ol, od)) = open
                    && oe as usize == i0
                    && od == frame.in_layer_depth
                {
                    open = Some((os, i1 as u32, ol || span_has_layer, od));
                } else {
                    flush_open_span(&mut open, &mut best, &mut best_len);
                    open = Some((i0 as u32, i1 as u32, span_has_layer, frame.in_layer_depth));
                }
                last_accepted_end = i1;
                continue;
            }

            let now_self_layer = (k.shift[i].flags & shift::SELF_LAYER) != 0;
            let was_self_layer = (was_shift.flags & shift::SELF_LAYER) != 0;
            if depth < MAX_SPAN_WALK_DEPTH
                && now.capture_slot == 0
                && was.capture_slot == 0
                && now_self_layer == was_self_layer
                && exported_inh_exact_eq(self, i, o)
                && let Some(first_child) = self.first_paint_child(tree_order, Some(i), n)
            {
                if now_self_layer {
                    if let Some((opened_layers, cmp)) =
                        self.self_layer_descent_ok(i, o, first_child, tree_order)
                    {
                        *proof_compared += cmp;
                        flush_open_span(&mut open, &mut best, &mut best_len);
                        let child_end_limit = frame
                            .layer_end_limit
                            .min(i1.saturating_sub(opened_layers))
                            .min((was.inst[1] as usize).saturating_sub(opened_layers));
                        stack[depth] = WalkFrame {
                            node: first_child,
                            parent_end: end,
                            parent_old: o_raw,
                            in_layer_depth: frame.in_layer_depth + opened_layers,
                            layer_end_limit: child_end_limit,
                        };
                        depth += 1;
                    } else {
                        flush_open_span(&mut open, &mut best, &mut best_len);
                    }
                } else {
                    stack[depth] = WalkFrame {
                        node: first_child,
                        parent_end: end,
                        parent_old: o_raw,
                        in_layer_depth: frame.in_layer_depth,
                        layer_end_limit: frame.layer_end_limit,
                    };
                    depth += 1;
                }
            } else {
                flush_open_span(&mut open, &mut best, &mut best_len);
            }
        }

        flush_open_span(&mut open, &mut best, &mut best_len);
        best[..best_len].sort_unstable_by_key(|&(sp, _)| sp.start);
        let mut any_layers = false;
        for (idx, &(sp, has_layers)) in best[..best_len].iter().enumerate() {
            out_spans[idx] = sp;
            any_layers |= has_layers;
        }
        (out_spans, best_len as u8, any_layers)
    }
}