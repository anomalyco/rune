//! Bounded spatial clustering for dense or reordered primitive changes (`Area::Many` and
//! reordered `Area::All` fallbacks).
//!
//! When dense charts, sparklines, perf dashboards (`Shape`, `Kind::Triangle`, `Kind::Segment`,
//! `Kind::Rect`, plus mixed `Kind::Glyph` readouts), or reordered/length-shifted streaming panes
//! change across disjoint screen regions (for example a live performance overlay and a timeline
//! indicator), folding the differing middle slice into a single bounding box can span more than
//! `MOST` of the target and force a full-window redraw.
//!
//! This module runs on both `Area::Many` and reordered `Area::All` middle-union fallbacks after
//! `prefix_layer_clip` has validated any open enclosing `Kind::Layer` scopes. It tracks an inline
//! clip stack across balanced pointwise (`layer_is_in_place`) `Kind::Layer .. Kind::LayerEnd`
//! markers, skips synced byte-identical interior runs on both equal-length and unequal-length
//! slices (monotonic two-pointer alignment), bins every changed or reordered old and new record
//! into a fixed `8x8` stack grid under a strict work cap, and merges clusters into at most
//! `RECTS` strictly non-overlapping dirty rectangles. Any non-pointwise layer (blur, rotation,
//! affine/perspective transform, custom shader, drop shadow, motion blur, scroll-fade blur),
//! unbalanced or overflowing layer depth, effect, backdrop blur, unknown kind, non-finite
//! geometry, work-cap overrun, or `> MOST` coverage fails closed cleanly.

use crate::render::{Instance, Kind};

use super::super::{InlineArea, MANY, RECTS};
use super::flat_rect::{MAX_SYM_HOLES, finalize_with_holes_inline, push_hole, push_rect_diff};
use super::many_flat::{ManySymPair, extract_many_sym_pairs};
use super::{
    area_u64, bounds, bounds_from_quad, clip_bounds, intersect_rect, join, layer_is_in_place,
    push_near,
};

/// Coarse spatial grid dimension (`GRID * GRID = 64` stack buckets; bounded `O(1)` merge).
const GRID: usize = 8;
/// Hard cap on total old + new middle-slice instances scanned before delegating to `middle_union`.
const MAX_CLUSTER_INSTANCES: usize = 32_768;
/// Maximum balanced `Kind::Layer` nesting depth tracked inline inside `try_cluster_middle`.
const MAX_LAYER_DEPTH: usize = 8;
/// Maximum local shift probed on either side when resyncing unequal-length middle slices.
const SYNC_WINDOW: usize = 32;
/// Total probe budget per frame for unequal-length interior resync so worst-case work stays O(N).
pub(super) const SYNC_PROBE_BUDGET: usize = 4_096;
/// Maximum share of `ctx.max_area` (`MOST`) admitted for tight glyph-only (`other_count > geom * 8`)
/// clustered updates before delegating to the fallback union path.
const GLYPH_CLUSTER_MAX_SHARE: f32 = 0.45;

/// Direction and offset to advance one side to lock onto an unchanged interior run.
#[derive(Clone, Copy)]
pub(super) enum SyncShift {
    AdvanceNew(usize),
    AdvanceOld(usize),
}

#[inline]
pub(super) fn fast_same_inst(a: &Instance, b: &Instance) -> bool {
    a.params[1].to_bits() == b.params[1].to_bits()
        && a.rect[0].to_bits() == b.rect[0].to_bits()
        && bytemuck::bytes_of(a) == bytemuck::bytes_of(b)
}

#[inline]
fn anchor_matches(old_mid: &[Instance], oi: usize, new_mid: &[Instance], ni: usize) -> bool {
    if !fast_same_inst(&old_mid[oi], &new_mid[ni]) {
        return false;
    }
    if oi + 1 < old_mid.len() && ni + 1 < new_mid.len() {
        fast_same_inst(&old_mid[oi + 1], &new_mid[ni + 1])
    } else {
        true
    }
}

/// Searches for a monotonic shift `(oi, ni + d)` or `(oi + d, ni)` locking onto a shared
/// unchanged interior run, probing the exact remaining length delta in `O(1)` first before a
/// bounded `SYNC_WINDOW` scan.
pub(super) fn find_sync_shift(
    old_mid: &[Instance],
    oi: usize,
    new_mid: &[Instance],
    ni: usize,
    budget: &mut usize,
) -> Option<SyncShift> {
    if *budget == 0 || oi >= old_mid.len() || ni >= new_mid.len() {
        return None;
    }
    let old_rem = old_mid.len() - oi;
    let new_rem = new_mid.len() - ni;
    if new_rem > old_rem {
        let d = new_rem - old_rem;
        *budget = budget.saturating_sub(1);
        if anchor_matches(old_mid, oi, new_mid, ni + d) {
            return Some(SyncShift::AdvanceNew(d));
        }
    } else if old_rem > new_rem {
        let d = old_rem - new_rem;
        *budget = budget.saturating_sub(1);
        if anchor_matches(old_mid, oi + d, new_mid, ni) {
            return Some(SyncShift::AdvanceOld(d));
        }
    }
    let max_new = SYNC_WINDOW.min(new_rem.saturating_sub(1));
    let max_old = SYNC_WINDOW.min(old_rem.saturating_sub(1));
    let limit = max_new.max(max_old);
    for d in 1..=limit {
        if d <= max_new {
            if *budget == 0 {
                return None;
            }
            *budget -= 1;
            if anchor_matches(old_mid, oi, new_mid, ni + d) {
                return Some(SyncShift::AdvanceNew(d));
            }
        }
        if d <= max_old {
            if *budget == 0 {
                return None;
            }
            *budget -= 1;
            if anchor_matches(old_mid, oi + d, new_mid, ni) {
                return Some(SyncShift::AdvanceOld(d));
            }
        }
    }
    None
}

/// Outcome of attempting to spatially cluster a `> MANY` or reordered middle slice.
pub(super) enum ClusterOutcome {
    /// Strictly non-overlapping dirty rectangles (`<= RECTS`) whose total area is `<= MOST`.
    Clustered(Vec<[u32; 4]>),
    /// Total dirty area exceeds `MOST` of the target; escalate directly to the caller's fallback.
    Many,
    /// Encountered a non-local hazard (non-pointwise `Kind::Layer`, `Kind::Effect`,
    /// `Kind::BackdropBlur`, unknown kind, or non-finite geometry); fail closed directly to
    /// `Area::All`.
    Unsafe,
    /// Not eligible for dense-primitive clustering (unbalanced or too-deep layer scope, work-cap
    /// overrun, or non-geometric bulk change); delegate cleanly to the existing `middle_union`
    /// path.
    Fallback,
}

#[derive(Clone, Copy)]
struct ClipStack {
    prefix: Option<[u32; 4]>,
    clips: [[u32; 4]; MAX_LAYER_DEPTH],
    depth: usize,
}

impl ClipStack {
    #[inline]
    const fn new(prefix: Option<[u32; 4]>) -> Self {
        Self {
            prefix,
            clips: [[0; 4]; MAX_LAYER_DEPTH],
            depth: 0,
        }
    }

    #[inline]
    fn active(&self) -> Option<[u32; 4]> {
        if self.depth > 0 {
            Some(self.clips[self.depth - 1])
        } else {
            self.prefix
        }
    }

    #[inline]
    fn push(&mut self, clip: [u32; 4]) -> Option<[u32; 4]> {
        if self.depth >= MAX_LAYER_DEPTH {
            return None;
        }
        let next = self
            .active()
            .map_or(clip, |p| intersect_rect(p, clip).unwrap_or([0; 4]));
        self.clips[self.depth] = next;
        self.depth += 1;
        Some(next)
    }

    #[inline]
    fn pop(&mut self) -> bool {
        if self.depth == 0 {
            return false;
        }
        self.depth -= 1;
        true
    }
}

#[derive(Clone, Copy)]
struct BinCtx {
    w2: u64,
    h2: u64,
    max_area: f32,
    check_max: bool,
}

enum Step {
    Layer(Option<[u32; 4]>),
    LayerEnd,
    Plain { is_geom: bool, rect: Option<[u32; 4]> },
    Fallback,
    Unsafe,
}

#[inline]
fn step_instance(inst: &Instance, size: (u32, u32), stack: &mut ClipStack) -> Step {
    let Some(kind) = inst.kind() else {
        return Step::Unsafe;
    };
    let is_geom = match kind {
        Kind::Layer => {
            if !layer_is_in_place(inst)
                || !inst.rect.iter().all(|v| v.is_finite())
                || !inst.clip.iter().all(|v| v.is_finite())
            {
                return Step::Unsafe;
            }
            let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds() else {
                return Step::Unsafe;
            };
            if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) {
                return Step::Unsafe;
            }
            let Some(next_clip) = stack.push(clip_bounds(inst.clip, size)) else {
                return Step::Fallback;
            };
            let rect = bounds_from_quad(x0, y0, x1, y1, inst.clip, size)
                .and_then(|r| intersect_rect(r, next_clip));
            return Step::Layer(rect);
        }
        Kind::LayerEnd => {
            return if stack.pop() {
                Step::LayerEnd
            } else {
                Step::Fallback
            };
        }
        Kind::Effect | Kind::BackdropBlur => return Step::Unsafe,
        Kind::Rect
        | Kind::Segment
        | Kind::Triangle
        | Kind::Gradient
        | Kind::Dashed
        | Kind::Radial => true,
        Kind::Shadow | Kind::Inset | Kind::Glyph | Kind::Image => false,
    };
    if !inst.rect.iter().all(|v| v.is_finite()) || !inst.clip.iter().all(|v| v.is_finite()) {
        return Step::Unsafe;
    }
    if matches!(kind, Kind::Rect | Kind::Shadow)
        && inst.uv[2] < 0.0
        && !inst.uv.iter().all(|v| v.is_finite())
    {
        return Step::Unsafe;
    }
    let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds() else {
        return Step::Unsafe;
    };
    if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) {
        return Step::Unsafe;
    }
    let rect = bounds_from_quad(x0, y0, x1, y1, inst.clip, size)
        .and_then(|r| stack.active().map_or(Some(r), |c| intersect_rect(r, c)));
    Step::Plain { is_geom, rect }
}

#[inline]
fn bin_rect(
    buckets: &mut [Option<[u32; 4]>; GRID * GRID],
    r: [u32; 4],
    bin: BinCtx,
) -> bool {
    let bx = (((u64::from(r[0]) + u64::from(r[2])) * GRID as u64) / bin.w2)
        .min((GRID - 1) as u64) as usize;
    let by = (((u64::from(r[1]) + u64::from(r[3])) * GRID as u64) / bin.h2)
        .min((GRID - 1) as u64) as usize;
    let slot = &mut buckets[by * GRID + bx];
    let next = slot.map_or(r, |b| join(b, r));
    if bin.check_max && area_u64(next) as f32 > bin.max_area {
        return false;
    }
    *slot = Some(next);
    true
}

#[inline]
fn apply_step(
    step: Step,
    buckets: &mut [Option<[u32; 4]>; GRID * GRID],
    geom_count: &mut usize,
    other_count: &mut usize,
    bin: BinCtx,
) -> Option<ClusterOutcome> {
    match step {
        Step::Layer(rect) => {
            if let Some(r) = rect && !bin_rect(buckets, r, bin) {
                return Some(ClusterOutcome::Many);
            }
            None
        }
        Step::LayerEnd => None,
        Step::Plain { is_geom, rect } => {
            if is_geom {
                *geom_count += 1;
            } else {
                *other_count += 1;
            }
            if let Some(r) = rect && !bin_rect(buckets, r, bin) {
                return Some(ClusterOutcome::Many);
            }
            None
        }
        Step::Fallback => Some(ClusterOutcome::Fallback),
        Step::Unsafe => Some(ClusterOutcome::Unsafe),
    }
}

#[inline]
fn step_synced_skip(
    inst: &Instance,
    size: (u32, u32),
    old_stack: &mut ClipStack,
    new_stack: &mut ClipStack,
    synced_depth: &mut usize,
) -> Option<ClusterOutcome> {
    match step_instance(inst, size, old_stack) {
        Step::Layer(_) => {
            new_stack.clips[new_stack.depth] = old_stack.clips[old_stack.depth - 1];
            new_stack.depth += 1;
            *synced_depth += 1;
            None
        }
        Step::LayerEnd => {
            new_stack.pop();
            *synced_depth -= 1;
            None
        }
        Step::Plain { .. } => None,
        Step::Fallback => Some(ClusterOutcome::Fallback),
        Step::Unsafe => Some(ClusterOutcome::Unsafe),
    }
}

#[inline]
fn rects_overlap(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

fn collapse_overlaps(rects: &mut Vec<[u32; 4]>) {
    let mut i = 0;
    while i < rects.len() {
        let mut merged = false;
        let mut j = i + 1;
        while j < rects.len() {
            if rects_overlap(rects[i], rects[j]) {
                let rj = rects.swap_remove(j);
                rects[i] = join(rects[i], rj);
                merged = true;
            } else {
                j += 1;
            }
        }
        if merged {
            i = 0;
        } else {
            i += 1;
        }
    }
}

/// Validated target geometry and open prefix layer state passed into [`try_cluster_middle`].
#[derive(Clone, Copy)]
pub(super) struct ClusterCtx {
    pub size: (u32, u32),
    pub prefix_clip: Option<[u32; 4]>,
    pub prefix_depth: usize,
    pub max_area: f32,
    pub is_reordered: bool,
}

struct WalkState {
    buckets: [Option<[u32; 4]>; GRID * GRID],
    old_stack: ClipStack,
    new_stack: ClipStack,
    synced_depth: usize,
    geom_count: usize,
    other_count: usize,
    skipped_unchanged: usize,
    probe_budget: usize,
}

fn walk_cluster_segment(
    old_seg: &[Instance],
    new_seg: &[Instance],
    size: (u32, u32),
    bin: BinCtx,
    w: &mut WalkState,
) -> Option<ClusterOutcome> {
    if old_seg.len() == new_seg.len() {
        for (o, n) in old_seg.iter().zip(new_seg) {
            if w.old_stack.depth == w.synced_depth
                && w.new_stack.depth == w.synced_depth
                && fast_same_inst(o, n)
            {
                if let Some(stop) =
                    step_synced_skip(o, size, &mut w.old_stack, &mut w.new_stack, &mut w.synced_depth)
                {
                    return Some(stop);
                }
                w.skipped_unchanged += 1;
                continue;
            }
            let o_step = step_instance(o, size, &mut w.old_stack);
            w.synced_depth = w.synced_depth.min(w.old_stack.depth);
            if let Some(stop) = apply_step(o_step, &mut w.buckets, &mut w.geom_count, &mut w.other_count, bin) {
                return Some(stop);
            }
            let n_step = step_instance(n, size, &mut w.new_stack);
            w.synced_depth = w.synced_depth.min(w.new_stack.depth);
            if let Some(stop) = apply_step(n_step, &mut w.buckets, &mut w.geom_count, &mut w.other_count, bin) {
                return Some(stop);
            }
        }
        return None;
    }
    let (mut oi, mut ni) = (0usize, 0usize);
    while oi < old_seg.len() && ni < new_seg.len() {
        let synced = w.old_stack.depth == w.synced_depth && w.new_stack.depth == w.synced_depth;
        if synced && fast_same_inst(&old_seg[oi], &new_seg[ni]) {
            if let Some(stop) = step_synced_skip(
                &old_seg[oi],
                size,
                &mut w.old_stack,
                &mut w.new_stack,
                &mut w.synced_depth,
            ) {
                return Some(stop);
            }
            w.skipped_unchanged += 1;
            oi += 1;
            ni += 1;
            continue;
        }
        if synced
            && let Some(shift) = find_sync_shift(old_seg, oi, new_seg, ni, &mut w.probe_budget)
        {
            match shift {
                SyncShift::AdvanceNew(d) => {
                    for inst in &new_seg[ni..ni + d] {
                        let step = step_instance(inst, size, &mut w.new_stack);
                        w.synced_depth = w.synced_depth.min(w.new_stack.depth);
                        if let Some(stop) =
                            apply_step(step, &mut w.buckets, &mut w.geom_count, &mut w.other_count, bin)
                        {
                            return Some(stop);
                        }
                    }
                    ni += d;
                    continue;
                }
                SyncShift::AdvanceOld(d) => {
                    for inst in &old_seg[oi..oi + d] {
                        let step = step_instance(inst, size, &mut w.old_stack);
                        w.synced_depth = w.synced_depth.min(w.old_stack.depth);
                        if let Some(stop) =
                            apply_step(step, &mut w.buckets, &mut w.geom_count, &mut w.other_count, bin)
                        {
                            return Some(stop);
                        }
                    }
                    oi += d;
                    continue;
                }
            }
        }
        let o_step = step_instance(&old_seg[oi], size, &mut w.old_stack);
        w.synced_depth = w.synced_depth.min(w.old_stack.depth);
        if let Some(stop) = apply_step(o_step, &mut w.buckets, &mut w.geom_count, &mut w.other_count, bin) {
            return Some(stop);
        }
        let n_step = step_instance(&new_seg[ni], size, &mut w.new_stack);
        w.synced_depth = w.synced_depth.min(w.new_stack.depth);
        if let Some(stop) = apply_step(n_step, &mut w.buckets, &mut w.geom_count, &mut w.other_count, bin) {
            return Some(stop);
        }
        oi += 1;
        ni += 1;
    }
    for inst in &old_seg[oi..] {
        let step = step_instance(inst, size, &mut w.old_stack);
        w.synced_depth = w.synced_depth.min(w.old_stack.depth);
        if let Some(stop) = apply_step(step, &mut w.buckets, &mut w.geom_count, &mut w.other_count, bin) {
            return Some(stop);
        }
    }
    for inst in &new_seg[ni..] {
        let step = step_instance(inst, size, &mut w.new_stack);
        w.synced_depth = w.synced_depth.min(w.new_stack.depth);
        if let Some(stop) = apply_step(step, &mut w.buckets, &mut w.geom_count, &mut w.other_count, bin) {
            return Some(stop);
        }
    }
    None
}

/// Attempts to cluster the differing middle slices `old_mid` and `new_mid` (plus any matching
/// closing tail in `suffix`) into at most `RECTS` dirty rectangles whose total area stays within
/// `ctx.max_area`.
///
/// Caller must have validated any open enclosing prefix `Kind::Layer` scopes via
/// `prefix_layer_clip`, passing their intersected `ctx.prefix_clip` and nesting count
/// `ctx.prefix_depth`.
pub(super) fn try_cluster_middle(
    prefix: &[Instance],
    old_mid: &[Instance],
    new_mid: &[Instance],
    suffix: &[Instance],
    ctx: ClusterCtx,
    suffix_occluders: &[[u32; 4]],
    sub_scratch: &mut Vec<[u32; 4]>,
) -> ClusterOutcome {
    if ctx.size.0 == 0 || ctx.size.1 == 0 {
        return ClusterOutcome::Fallback;
    }
    let mut scanned = old_mid.len().saturating_add(new_mid.len());
    if scanned > MAX_CLUSTER_INSTANCES {
        return ClusterOutcome::Fallback;
    }

    let check_max = suffix_occluders.is_empty();
    let bin = BinCtx {
        w2: u64::from(ctx.size.0) * 2,
        h2: u64::from(ctx.size.1) * 2,
        max_area: ctx.max_area,
        check_max,
    };
    let mut sym_pairs: [Option<ManySymPair>; MAX_SYM_HOLES] = [None; MAX_SYM_HOLES];
    let sym_count = extract_many_sym_pairs(prefix, old_mid, new_mid, ctx.size, &mut sym_pairs);
    let mut holes: Vec<[u32; 4]> = Vec::new();
    let mut sym_strips: Vec<[u32; 4]> = Vec::new();
    let mut w = WalkState {
        buckets: [None; GRID * GRID],
        old_stack: ClipStack::new(ctx.prefix_clip),
        new_stack: ClipStack::new(ctx.prefix_clip),
        synced_depth: 0,
        geom_count: 0,
        other_count: 0,
        skipped_unchanged: 0,
        probe_budget: SYNC_PROBE_BUDGET,
    };
    let same_len = old_mid.len() == new_mid.len();

    let (mut seg_o, mut seg_n) = (0usize, 0usize);
    for pair in sym_pairs[..sym_count].iter().flatten() {
        if let Some(stop) = walk_cluster_segment(
            &old_mid[seg_o..pair.old_idx],
            &new_mid[seg_n..pair.new_idx],
            ctx.size,
            bin,
            &mut w,
        ) {
            return stop;
        }
        if w.old_stack.depth != w.new_stack.depth
            || w.old_stack.clips[..w.old_stack.depth] != w.new_stack.clips[..w.new_stack.depth]
        {
            return ClusterOutcome::Unsafe;
        }
        w.synced_depth = w.old_stack.depth;
        let active = w.old_stack.active();
        let eff_inter = active.map_or(Some(pair.inter), |c| intersect_rect(pair.inter, c));
        if let Some(hi) = eff_inter {
            push_hole(&mut holes, hi);
        }
        if !pair.identical {
            for inst in [&old_mid[pair.old_idx], &new_mid[pair.new_idx]] {
                if let Some(r) = bounds(inst, ctx.size)
                    .and_then(|r| active.map_or(Some(r), |c| intersect_rect(r, c)))
                {
                    match eff_inter {
                        Some(hi) => push_rect_diff(r, hi, &mut sym_strips),
                        None => sym_strips.push(r),
                    }
                }
            }
            w.geom_count += 2;
        }
        seg_o = pair.old_idx + 1;
        seg_n = pair.new_idx + 1;
    }
    if let Some(stop) =
        walk_cluster_segment(&old_mid[seg_o..], &new_mid[seg_n..], ctx.size, bin, &mut w)
    {
        return stop;
    }

    if w.old_stack.depth != w.new_stack.depth {
        return ClusterOutcome::Unsafe;
    }

    // Phase 1: walk any shared suffix tail needed to close layers opened inside the middle slice
    // (for example a panel whose `Kind::Layer` sits in `old_mid`/`new_mid` while its matching
    // `Kind::LayerEnd` was trimmed into the common suffix).
    let mut suffix_idx = 0usize;
    while w.old_stack.depth > 0 {
        let Some(inst) = suffix.get(suffix_idx) else {
            return ClusterOutcome::Unsafe;
        };
        scanned = scanned.saturating_add(1);
        if scanned > MAX_CLUSTER_INSTANCES {
            return ClusterOutcome::Fallback;
        }
        if w.old_stack.depth == w.synced_depth && w.new_stack.depth == w.synced_depth {
            if let Some(stop) = step_synced_skip(
                inst,
                ctx.size,
                &mut w.old_stack,
                &mut w.new_stack,
                &mut w.synced_depth,
            ) {
                return stop;
            }
        } else {
            let o_step = step_instance(inst, ctx.size, &mut w.old_stack);
            w.synced_depth = w.synced_depth.min(w.old_stack.depth);
            if let Some(stop) =
                apply_step(o_step, &mut w.buckets, &mut w.geom_count, &mut w.other_count, bin)
            {
                return stop;
            }
            let n_step = step_instance(inst, ctx.size, &mut w.new_stack);
            w.synced_depth = w.synced_depth.min(w.new_stack.depth);
            if let Some(stop) =
                apply_step(n_step, &mut w.buckets, &mut w.geom_count, &mut w.other_count, bin)
            {
                return stop;
            }
        }
        suffix_idx += 1;
    }

    // Phase 2: verify every layer still open from the common prefix closes cleanly in the remaining
    // suffix so an unbalanced opening prefix layer always fails closed.
    if ctx.prefix_depth > 0 {
        let mut open = ctx.prefix_depth;
        for inst in &suffix[suffix_idx..] {
            match inst.kind() {
                Some(Kind::Layer) => {
                    let Some(next) = open.checked_add(1) else {
                        return ClusterOutcome::Unsafe;
                    };
                    open = next;
                }
                Some(Kind::LayerEnd) => {
                    let Some(next) = open.checked_sub(1) else {
                        return ClusterOutcome::Unsafe;
                    };
                    open = next;
                }
                None => return ClusterOutcome::Unsafe,
                Some(_) => {}
            }
        }
        if open != 0 {
            return ClusterOutcome::Unsafe;
        }
    }

    if sym_count > 0 {
        let mut combined = Vec::with_capacity(sym_strips.len() + GRID * GRID);
        combined.extend_from_slice(&sym_strips);
        combined.extend(w.buckets.into_iter().flatten());
        let InlineArea::Rects(list) = finalize_with_holes_inline(&mut combined, &holes, ctx.size)
        else {
            return ClusterOutcome::Many;
        };
        let mut rects = list.to_vec();
        if !suffix_occluders.is_empty() {
            rects = super::super::occlude::subtract_occluders(rects, suffix_occluders, sub_scratch);
        }
        let total: u64 = rects.iter().map(|&r| area_u64(r)).sum();
        if total as f32 > ctx.max_area {
            return ClusterOutcome::Many;
        }
        rects.sort_unstable_by_key(|r| (r[1], r[0], r[3], r[2]));
        return ClusterOutcome::Clustered(rects);
    }

    let admit_geom = if ctx.is_reordered {
        (!same_len && (w.geom_count > 0 || w.other_count > 0))
            || (w.skipped_unchanged >= 16 && (w.geom_count > 0 || w.other_count > 0))
            || (w.geom_count >= 16
                && (w.geom_count > MANY / 4
                    || w.geom_count >= w.other_count
                    || w.geom_count.saturating_mul(8) >= w.other_count))
    } else {
        w.geom_count > MANY / 4
            || (w.geom_count > 0 && w.geom_count >= w.other_count)
            || (w.geom_count >= 16 && w.geom_count.saturating_mul(8) >= w.other_count)
            || (!same_len && w.skipped_unchanged >= 16 && (w.geom_count > 0 || w.other_count > 0))
    };
    let tight_glyph_only = !ctx.is_reordered
        && !old_mid.is_empty()
        && !new_mid.is_empty()
        && w.other_count > w.geom_count.saturating_mul(8);
    if !admit_geom && !tight_glyph_only {
        return ClusterOutcome::Fallback;
    }
    let area_limit = if admit_geom { ctx.max_area } else { GLYPH_CLUSTER_MAX_SHARE * ctx.max_area };

    let mut rects = Vec::with_capacity(RECTS.max(8));
    for b in w.buckets.into_iter().flatten() {
        push_near(&mut rects, b);
    }

    while rects.len() > RECTS {
        if check_max {
            let total: u64 = rects.iter().map(|&r| area_u64(r)).sum();
            if total as f32 > area_limit {
                return if admit_geom { ClusterOutcome::Many } else { ClusterOutcome::Fallback };
            }
        }
        let mut best = (u64::MAX, u64::MAX, 0usize, 1usize);
        for a in 0..rects.len() {
            let area_a = area_u64(rects[a]);
            for b in a + 1..rects.len() {
                let union_area = area_u64(join(rects[a], rects[b]));
                let waste = union_area
                    .saturating_sub(area_a)
                    .saturating_sub(area_u64(rects[b]));
                if (waste, union_area) < (best.0, best.1) {
                    best = (waste, union_area, a, b);
                    if waste == 0 {
                        break;
                    }
                }
            }
        }
        let rb = rects.swap_remove(best.3);
        let ra = rects.swap_remove(best.2);
        push_near(&mut rects, join(ra, rb));
    }

    if !suffix_occluders.is_empty() {
        rects = super::super::occlude::subtract_occluders(rects, suffix_occluders, sub_scratch);
        collapse_overlaps(&mut rects);
    }

    let total: u64 = rects.iter().map(|&r| area_u64(r)).sum();
    if total as f32 > area_limit || total as f32 > ctx.max_area {
        return if admit_geom { ClusterOutcome::Many } else { ClusterOutcome::Fallback };
    }
    rects.sort_unstable_by_key(|r| (r[1], r[0], r[3], r[2]));
    ClusterOutcome::Clustered(rects)
}

#[cfg(test)]
#[path = "primitive_clusters_reorder_tests.rs"]
mod reorder_tests;