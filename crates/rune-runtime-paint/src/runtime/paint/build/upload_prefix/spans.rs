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
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use crate::render::upload::prefix::{
    MAX_UPLOAD_CLEAN_SPANS, PrefixExclusionRanges, UploadCleanSpan, span_disjoint_from_ranges,
};

use super::certify::{exported_inh_exact_eq, has_layer_or_effect_inst, pass0_inst_end};
use super::*;

#[doc(hidden)] pub use rune_present::composite::CompositeShift;

/// Maximum inline retained shift entries tracked across frames for post-retained certification.
#[doc(hidden)] pub const MAX_RETAINED_SHIFT_SLOTS: usize = 8;

/// Validates and coalesces sorted non-empty retained shift entries into strictly increasing
/// `(z_slot, inserted)` slots, returning `None` on overflow (`> 8`), unsorted/out-of-bounds
/// entries, or `base_len + sum(inserted) != comp_len`.
#[doc(hidden)] pub fn collect_coalesced_shifts(
    entries: &[rune_present::composite::CompositeShift],
    base_len: usize,
    comp_len: usize,
) -> Option<([(u32, u32); MAX_RETAINED_SHIFT_SLOTS], u8)> {
    if entries.len() > MAX_RETAINED_SHIFT_SLOTS || comp_len > u32::MAX as usize {
        return None;
    }
    let mut out = [(0u32, 0u32); MAX_RETAINED_SHIFT_SLOTS];
    let (mut len, mut total_ins) = (0usize, 0usize);
    for &e in entries {
        if e.inserted == 0 { continue; }
        if e.z_slot > base_len { return None; }
        total_ins = total_ins.checked_add(e.inserted)?;
        let (z, ins) = (u32::try_from(e.z_slot).ok()?, u32::try_from(e.inserted).ok()?);
        if len > 0 {
            let prev = &mut out[len - 1];
            if z < prev.0 { return None; }
            if z == prev.0 {
                prev.1 = prev.1.checked_add(ins)?;
                continue;
            }
        }
        out[len] = (z, ins);
        len += 1;
    }
    (base_len.checked_add(total_ins) == Some(comp_len)).then_some((out, len as u8))
}

/// Invokes `f(base_start, base_end, shift)` for each disjoint non-empty post-retained base
/// segment in `[0..shared_base)` whose cumulative retained insertion offset matches (`shift > 0`).
#[doc(hidden)] pub fn for_each_matched_shift_segment(
    cur: &[(u32, u32)],
    prev: &[(u32, u32)],
    shared_base: usize,
    mut f: impl FnMut(usize, usize, usize),
) {
    let (mut b, mut ci, mut pi, mut c_shift, mut p_shift) = (0, 0, 0, 0usize, 0usize);
    while b < shared_base {
        while ci < cur.len() && cur[ci].0 as usize == b { c_shift += cur[ci].1 as usize; ci += 1; }
        while pi < prev.len() && prev[pi].0 as usize == b { p_shift += prev[pi].1 as usize; pi += 1; }
        let next_c = cur.get(ci).map_or(shared_base, |s| (s.0 as usize).min(shared_base));
        let next_p = prev.get(pi).map_or(shared_base, |s| (s.0 as usize).min(shared_base));
        let next_b = next_c.min(next_p);
        if next_b <= b { break; }
        if c_shift == p_shift && c_shift > 0 { f(b, next_b, c_shift); }
        b = next_b;
    }
}

/// Minimum contiguous instance count required to emit an interior clean span (`32` instances).
#[doc(hidden)] pub const MIN_CLEAN_SPAN_INSTANCES: usize = 32;

/// Maximum interior clean spans collected by the tree walk (`16` inline stack slots).
#[doc(hidden)] pub const MAX_INTERIOR_CLEAN_SPANS: usize = MAX_UPLOAD_CLEAN_SPANS;

/// Maximum pre-child box instances compared on an open container during interior span discovery
/// (matching `certify.rs` / `retained.rs`, e.g. a 1-quad panel background).
const MAX_ANCESTOR_BOX_INSTANCES: usize = 8;

/// Fixed-capacity traversal stack depth (zero heap allocations).
const MAX_SPAN_WALK_DEPTH: usize = 64;

/// Upper bound on visited tree nodes during interior span discovery.
const MAX_SPAN_WALK_STEPS: usize = 4096;

/// Combined result of leading prefix, interior clean spans, and trailing suffix certification.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct CertifiedUploadRanges {
    #[doc(hidden)] pub prefix_len: usize,
    #[doc(hidden)] pub suffix_len: usize,
    #[doc(hidden)] pub clean_spans: [UploadCleanSpan; MAX_UPLOAD_CLEAN_SPANS],
    #[doc(hidden)] pub span_count: u8,
    #[doc(hidden)] pub proof_compared: u64,
    #[doc(hidden)] pub prefix_has_layers: bool,
}

impl CertifiedUploadRanges {
    #[doc(hidden)] pub const EMPTY: Self = Self {
        prefix_len: 0,
        suffix_len: 0,
        clean_spans: [UploadCleanSpan::EMPTY; MAX_UPLOAD_CLEAN_SPANS],
        span_count: 0,
        proof_compared: 0,
        prefix_has_layers: false,
    };

    #[inline]
    #[doc(hidden)] pub fn total_clean_instances(&self) -> usize {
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
    #[doc(hidden)] pub fn has_clean_ranges(&self) -> bool {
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
#[doc(hidden)] pub fn classify_layer_and_effect(slice: &[Instance]) -> (bool, bool, bool) {
    let mut depth = 0i32;
    let mut has_layer = false;
    let mut has_effect = false;
    for inst in slice {
        match inst.kind() {
            Some(crate::render::Kind::Layer) => {
                depth += 1;
                has_layer = true;
            }
            Some(crate::render::Kind::LayerEnd) => {
                depth -= 1;
                if depth < 0 {
                    return (true, true, false);
                }
            }
            Some(crate::render::Kind::Effect | crate::render::Kind::BackdropBlur) => {
                has_effect = true;
            }
            _ => {}
        }
    }
    (has_layer, has_effect, depth == 0)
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

/// Inserts `span` (`len >= MIN_CLEAN_SPAN_INSTANCES`) into sorted `spans[..*span_count]`, evicting
/// the shortest entry when full, and updates `prefix_has_layers`.
#[doc(hidden)] pub fn merge_clean_span(
    spans: &mut [UploadCleanSpan; MAX_INTERIOR_CLEAN_SPANS],
    span_count: &mut u8,
    span: UploadCleanSpan,
    has_layers: bool,
    prefix_has_layers: &mut bool,
) {
    if span.len() < MIN_CLEAN_SPAN_INSTANCES {
        return;
    }
    let count = (*span_count as usize).min(MAX_INTERIOR_CLEAN_SPANS);
    if count < MAX_INTERIOR_CLEAN_SPANS {
        spans[count] = span;
        *span_count = (count + 1) as u8;
        rune_core::sort::small_sort_unstable_by(&mut spans[..*span_count as usize], |a, b| {
            a.start < b.start
        });
        *prefix_has_layers |= has_layers;
        return;
    }
    let mut min_idx = 0usize;
    let mut min_len = spans[0].len();
    for (idx, sp) in spans.iter().enumerate().skip(1) {
        if sp.len() < min_len {
            min_idx = idx;
            min_len = sp.len();
        }
    }
    if span.len() > min_len {
        spans[min_idx] = span;
        rune_core::sort::small_sort_unstable_by(spans.as_mut_slice(), |a, b| a.start < b.start);
        *prefix_has_layers |= has_layers;
    }
}

/// Salvages clean interior sub-spans from a promoted `Hold` proof's certified `clean_spans`
/// around a follow-up splice's `[dirty_min..dirty_max_end)` window, clipping straddling spans
/// into surviving pre-dirty (and, when `!any_delta`, post-dirty) slices `>= 32` instances.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn salvage_hold_interior_spans(
    hold: crate::render::upload::prefix::UploadPrefixProof,
    instances: &[Instance],
    cur_len: usize,
    prefix_len: usize,
    suffix_len: usize,
    dirty: (usize, usize),
    any_delta: bool,
    clean_spans: &mut [UploadCleanSpan; MAX_INTERIOR_CLEAN_SPANS],
    span_count: &mut u8,
    prefix_has_layers: &mut bool,
) {
    let (dirty_min, dirty_max_end) = dirty;
    let shared_cap = cur_len
        .min(hold.base_len)
        .min(cur_len.saturating_sub(suffix_len));
    let mut try_push = |start: usize, end: usize, trimmed: bool| {
        if end.saturating_sub(start) < MIN_CLEAN_SPAN_INSTANCES
            || end > instances.len()
            || end > u32::MAX as usize
        {
            return;
        }
        let has_layers = if trimmed {
            let (hl, _, balanced) = classify_layer_and_effect(&instances[start..end]);
            if !balanced {
                return;
            }
            hl
        } else {
            hold.prefix_has_layers
        };
        let cand = UploadCleanSpan::new(start as u32, end as u32);
        let count = (*span_count as usize).min(MAX_INTERIOR_CLEAN_SPANS);
        if clean_spans[..count]
            .iter()
            .any(|sp| cand.start < sp.end && sp.start < cand.end)
        {
            return;
        }
        merge_clean_span(clean_spans, span_count, cand, has_layers, prefix_has_layers);
    };
    for &sp in hold.clean_spans() {
        let (s, e) = (sp.start as usize, sp.end as usize);
        if s >= e {
            continue;
        }
        let disjoint = e <= dirty_min || (!any_delta && s >= dirty_max_end);
        if s >= prefix_len && e <= shared_cap && disjoint {
            try_push(s, e, false);
            continue;
        }
        try_push(s.max(prefix_len), e.min(dirty_min).min(shared_cap), true);
        if !any_delta {
            try_push(s.max(dirty_max_end).max(prefix_len), e.min(shared_cap), true);
        }
    }
}

/// Salvages clean interior spans from a promoted `Hold` proof's certified trailing suffix when the
/// follow-up splice shrinks or invalidates `suffix_len` (e.g. a variable-arity trailing shape
/// splice where `[hold_suffix_start..dirty_min)` remains untouched at identical offsets).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn salvage_hold_suffix_spans(
    hold: crate::render::upload::prefix::UploadPrefixProof,
    pre_len: usize,
    cur_len: usize,
    prefix_len: usize,
    suffix_len: usize,
    dirty: (usize, usize),
    any_delta: bool,
    clean_spans: &mut [UploadCleanSpan; MAX_INTERIOR_CLEAN_SPANS],
    span_count: &mut u8,
    prefix_has_layers: &mut bool,
) {
    if hold.suffix_len <= suffix_len || pre_len != hold.base_len {
        return;
    }
    let (dirty_min, dirty_max_end) = dirty;
    let hold_suffix_start = hold.base_len.saturating_sub(hold.suffix_len);
    let shared_cap = cur_len
        .min(hold.base_len)
        .min(cur_len.saturating_sub(suffix_len));
    let mut try_push = |start: usize, end: usize| {
        if end.saturating_sub(start) < MIN_CLEAN_SPAN_INSTANCES || end > u32::MAX as usize {
            return;
        }
        let cand = UploadCleanSpan::new(start as u32, end as u32);
        let count = (*span_count as usize).min(MAX_INTERIOR_CLEAN_SPANS);
        if clean_spans[..count]
            .iter()
            .any(|sp| cand.start < sp.end && sp.start < cand.end)
        {
            return;
        }
        merge_clean_span(
            clean_spans,
            span_count,
            cand,
            hold.prefix_has_layers,
            prefix_has_layers,
        );
    };
    try_push(hold_suffix_start.max(prefix_len), dirty_min.min(shared_cap));
    if !any_delta {
        let post_start = dirty_max_end.max(hold_suffix_start).max(prefix_len);
        try_push(post_start, shared_cap);
    }
}

impl PaintBuildUploadPrefixSpansCoreExt for RuntimeCore {
    /// Collects exact sorted, disjoint `[start, end)` exclusion intervals for every custom layer
    /// draw (widened to its enclosing `SELF_LAYER` scope), failing closed on capacity overflow or
    /// lifted-root ambiguity so `collect_interior_clean_spans` admits clean spans between draws.
    fn collect_custom_draw_exclusions(
        &self,
        coord_shift: usize,
        retained_slot: Option<(usize, usize, bool)>,
    ) -> PrefixExclusionRanges {
        let mut out = PrefixExclusionRanges::EMPTY;
        let k = self.paint.keep.or_init();
        let bridge = self.paint.present.as_deref().filter(|b| b.has_base_stream());
        let mut note = |idx: u32| {
            let i = idx as usize;
            if coord_shift > 0 {
                if let Some((ret_start, ret_end, ret_at_depth_zero)) = retained_slot {
                    if i >= ret_end {
                        if let Some((lo, hi)) = self.enclosing_layer_bounds_for_instance(i - coord_shift) {
                            out.push(lo + coord_shift, (hi + coord_shift).max(i + 1));
                        } else if k.has_lifted { out.mark_overflow(); } else { out.push(i, i + 1); }
                    } else if i >= ret_start {
                        if ret_at_depth_zero { out.push(ret_start, ret_end); } else { out.mark_overflow(); }
                    } else if let Some((lo, hi)) = self.enclosing_layer_bounds_for_instance(i) {
                        out.push(lo, (if hi > ret_start { hi + coord_shift } else { hi }).max(i + 1));
                    } else if k.has_lifted { out.mark_overflow(); } else { out.push(i, i + 1); }
                } else if let Some(b) = bridge && let Some(base_i) = b.shifts.base_index_for(i) {
                    if let Some((lo, hi)) = self.enclosing_layer_bounds_for_instance(base_i) {
                        let (Ok(lo_u), Ok(hi_m1)) = (u32::try_from(lo), u32::try_from(hi.saturating_sub(1))) else {
                            out.mark_overflow();
                            return;
                        };
                        let lo_c = b.shifts.offset_for(lo_u) as usize;
                        let hi_c = if hi > lo { (b.shifts.offset_for(hi_m1) as usize).saturating_add(1) } else { lo_c };
                        out.push(lo_c, hi_c.max(i + 1));
                    } else if k.has_lifted { out.mark_overflow(); } else { out.push(i, i + 1); }
                } else {
                    out.mark_overflow();
                }
                return;
            }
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
        for d in &self.paint.effect_backdrops {
            note(d.at);
        }
        out.finalize();
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_interior_clean_spans(
        &self,
        n: usize,
        tree_order: bool,
        win_start: usize,
        win_end: usize,
        custom_bounds: (usize, usize),
        loop_dirty_bounds: (usize, usize),
        proof_compared: &mut u64,
    ) -> ([UploadCleanSpan; MAX_UPLOAD_CLEAN_SPANS], u8, bool) {
        self.collect_interior_clean_spans_shifted(
            n,
            tree_order,
            win_start,
            win_end,
            0,
            None,
            custom_bounds,
            loop_dirty_bounds,
            proof_compared,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_interior_clean_spans_shifted(
        &self,
        n: usize,
        tree_order: bool,
        win_start: usize,
        win_end: usize,
        coord_shift: usize,
        retained_slot: Option<(usize, usize, bool)>,
        custom_bounds: (usize, usize),
        loop_dirty_bounds: (usize, usize),
        proof_compared: &mut u64,
    ) -> ([UploadCleanSpan; MAX_UPLOAD_CLEAN_SPANS], u8, bool) {
        let mut out_spans = [UploadCleanSpan::EMPTY; MAX_UPLOAD_CLEAN_SPANS];
        if win_end.saturating_sub(win_start) < MIN_CLEAN_SPAN_INSTANCES {
            return (out_spans, 0, false);
        }
        let k = self.paint.keep.or_init();
        let Some(root_first) = self.first_paint_child(tree_order, None, n) else {
            return (out_spans, 0, false);
        };
        let live = self
            .paint
            .present
            .as_deref()
            .filter(|b| b.has_base_stream())
            .map_or(self.instances.as_slice(), |b| b.base_instances.as_slice());

        let custom_exclusions = self.collect_custom_draw_exclusions(coord_shift, retained_slot);
        let custom_exact = custom_exclusions.as_exact_slice();
        let (mut custom_lo, mut custom_hi) = custom_bounds;
        if custom_exact.is_none() && custom_hi > 0 && custom_lo < custom_hi {
            if coord_shift > 0 {
                if let Some((rs, _, _)) = retained_slot {
                    if k.has_lifted || custom_hi > rs { custom_hi = self.instances.len(); }
                } else {
                    (custom_lo, custom_hi) = (0, self.instances.len());
                }
            } else if let Some((_, hi)) = self.enclosing_layer_bounds_for_instance(custom_hi - 1) {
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
            let now_inst = now.inst(&k.rec_extras);
            let (i0, i1) = (now_inst[0] as usize, now_inst[1] as usize);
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
            if (frame.parent_old == NONE && was.up != 0)
                || (frame.parent_old != NONE
                    && (was.up == 0
                        || o < was.up as usize
                        || o - was.up as usize != frame.parent_old as usize))
            {
                flush_open_span(&mut open, &mut best, &mut best_len);
                continue;
            }

            let c0 = i0.saturating_add(coord_shift);
            let c1 = i1.saturating_add(coord_shift);
            if i0 >= last_accepted_end
                && i1 <= frame.layer_end_limit
                && c1 <= u32::MAX as usize
                && !hits_excluded(c0, c1)
                && self.subtree_is_unshifted_keep_copy(i, o_raw, frame.layer_end_limit)
            {
                let span_has_layer =
                    frame.in_layer_depth > 0 || (k.shift[i].flags & shift::HAS_LAYER) != 0;
                if let Some((os, oe, ol, od)) = open
                    && oe as usize == c0
                    && od == frame.in_layer_depth
                {
                    open = Some((os, c1 as u32, ol || span_has_layer, od));
                } else {
                    flush_open_span(&mut open, &mut best, &mut best_len);
                    open = Some((c0 as u32, c1 as u32, span_has_layer, frame.in_layer_depth));
                }
                last_accepted_end = i1;
                continue;
            }

            let now_self_layer = (k.shift[i].flags & shift::SELF_LAYER) != 0;
            let was_self_layer = (was_shift.flags & shift::SELF_LAYER) != 0;
            if depth < MAX_SPAN_WALK_DEPTH
                && now.capture_slot() == 0
                && was.capture_slot() == 0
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
                            .min((was.inst_end(&k.prev_rec_extras) as usize).saturating_sub(opened_layers));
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
                    // Compare up to `MAX_ANCESTOR_BOX_INSTANCES` pre-child instances (for example a
                    // 1-quad panel background) directly so clean containers do not fracture
                    // contiguous sibling spans into sub-32 fragments.
                    let child_inst0 = k.recs[first_child].inst_start as usize;
                    let own_len = child_inst0.saturating_sub(i0);
                    if own_len > 0 {
                        let was_inst = was.inst(&k.prev_rec_extras);
                        let own_c1 = child_inst0.saturating_add(coord_shift);
                        if own_len <= MAX_ANCESTOR_BOX_INSTANCES
                            && i0 >= last_accepted_end
                            && child_inst0 <= i1
                            && child_inst0 <= frame.layer_end_limit
                            && (was_inst[0] as usize) == i0
                            && child_inst0 <= (was_inst[1] as usize)
                            && own_c1 <= u32::MAX as usize
                            && !hits_excluded(c0, own_c1)
                            && let (Some(cur_own), Some(prev_own)) = (
                                live.get(i0..child_inst0),
                                k.instances.get(i0..child_inst0),
                            )
                            && !has_layer_or_effect_inst(cur_own)
                            && !has_layer_or_effect_inst(prev_own)
                        {
                            *proof_compared += own_len as u64;
                            if crate::render::upload::same(cur_own, prev_own) {
                                let span_has_layer = frame.in_layer_depth > 0;
                                if let Some((os, oe, ol, od)) = open
                                    && oe as usize == c0
                                    && od == frame.in_layer_depth
                                {
                                    open = Some((os, own_c1 as u32, ol || span_has_layer, od));
                                } else {
                                    flush_open_span(&mut open, &mut best, &mut best_len);
                                    open = Some((
                                        c0 as u32,
                                        own_c1 as u32,
                                        span_has_layer,
                                        frame.in_layer_depth,
                                    ));
                                }
                                last_accepted_end = child_inst0;
                            } else {
                                flush_open_span(&mut open, &mut best, &mut best_len);
                            }
                        } else {
                            flush_open_span(&mut open, &mut best, &mut best_len);
                        }
                    }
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
        rune_core::sort::small_sort_unstable_by(&mut best[..best_len], |a, b| {
            a.0.start < b.0.start
        });
        let mut any_layers = false;
        for (idx, &(sp, has_layers)) in best[..best_len].iter().enumerate() {
            out_spans[idx] = sp;
            any_layers |= has_layers;
        }
        (out_spans, best_len as u8, any_layers)
    }

    /// Scans a matched post-retained base segment `(seg_b0, seg_b1, shift)` clipped to
    /// `comp_window` and merges any certified stationary spans into `clean_spans`.
    #[allow(clippy::too_many_arguments)]
    fn merge_post_retained_clean_spans(
        &self,
        n: usize,
        tree_order: bool,
        seg: (usize, usize, usize),
        retained_slot: Option<(usize, usize, bool)>,
        comp_window: (usize, usize),
        custom_bounds: (usize, usize),
        loop_dirty_bounds: (usize, usize),
        clean_spans: &mut [UploadCleanSpan; MAX_INTERIOR_CLEAN_SPANS],
        span_count: &mut u8,
        prefix_has_layers: &mut bool,
        proof_compared: &mut u64,
    ) {
        let (seg_b0, seg_b1, shift) = seg;
        let post_comp_start = comp_window.0.max(seg_b0.saturating_add(shift));
        let post_comp_end = comp_window.1.min(seg_b1.saturating_add(shift));
        if post_comp_end.saturating_sub(post_comp_start) < MIN_CLEAN_SPAN_INSTANCES {
            return;
        }
        let k = self.paint.keep.or_init();
        let post_base_start = post_comp_start - shift;
        let post_base_cap = if k.has_lifted {
            pass0_inst_end(self, n, tree_order).unwrap_or(0)
        } else {
            seg_b1
        };
        let post_base_end = (post_comp_end - shift).min(post_base_cap).min(seg_b1).min(k.instances.len());
        let (post_spans, post_count, post_has_layers) = self.collect_interior_clean_spans_shifted(
            n, tree_order, post_base_start, post_base_end, shift, retained_slot,
            custom_bounds, loop_dirty_bounds, proof_compared,
        );
        for &sp in &post_spans[..post_count as usize] {
            #[cfg(debug_assertions)]
            debug_assert!(crate::render::upload::same(
                &self.instances[sp.start as usize..sp.end as usize],
                &k.instances[sp.start as usize - shift..sp.end as usize - shift],
            ));
            merge_clean_span(clean_spans, span_count, sp, post_has_layers, prefix_has_layers);
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildUploadPrefixSpansCoreExt {
    fn collect_custom_draw_exclusions(&self, coord_shift: usize, retained_slot: Option<(usize, usize, bool)>) -> PrefixExclusionRanges;
    fn collect_interior_clean_spans(&self, n: usize, tree_order: bool, win_start: usize, win_end: usize, custom_bounds: (usize, usize), loop_dirty_bounds: (usize, usize), proof_compared: &mut u64) -> ([UploadCleanSpan; MAX_UPLOAD_CLEAN_SPANS], u8, bool);
    fn collect_interior_clean_spans_shifted(&self, n: usize, tree_order: bool, win_start: usize, win_end: usize, coord_shift: usize, retained_slot: Option<(usize, usize, bool)>, custom_bounds: (usize, usize), loop_dirty_bounds: (usize, usize), proof_compared: &mut u64) -> ([UploadCleanSpan; MAX_UPLOAD_CLEAN_SPANS], u8, bool);
    fn merge_post_retained_clean_spans(&self, n: usize, tree_order: bool, seg: (usize, usize, usize), retained_slot: Option<(usize, usize, bool)>, comp_window: (usize, usize), custom_bounds: (usize, usize), loop_dirty_bounds: (usize, usize), clean_spans: &mut [UploadCleanSpan; MAX_INTERIOR_CLEAN_SPANS], span_count: &mut u8, prefix_has_layers: &mut bool, proof_compared: &mut u64);
}
