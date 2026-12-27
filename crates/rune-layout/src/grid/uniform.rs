//! Iterative `O(dirty)` uniform fixed-track CSS Grid fast path.

use crate::geom::{AvailableSpace, Line, MaybeMath, MaybeResolve, Point, Rect, ResolveOrZero, Size};
use crate::length::MAX_GRID_TRACKS;
use crate::scratch::{
    apply_alignment_fallback, compute_alignment_offset, compute_scrollable_overflow_contribution,
    sum_axis_gaps,
};
use crate::solver::{LayoutSolver, StepOutcome};
use crate::store::{LayoutStore, SlotId};
use crate::store::uniform::{
    MAX_UNIFORM_GRID_DIRTY, OverflowEdges, UniformDirtyState, UniformGridCache, UniformGridSig,
    inspect_uniform_auto, inspect_uniform_axis, is_uniform_grid_child, is_uniform_grid_container,
    rect_bits,
};
use crate::style::LayoutStyle;
use crate::types::{
    AlignContent, AlignContentKeyword, AlignItemsKeyword, AlignSelf, Baselines,
    BoxSizing, Layout, LayoutInput, LayoutOutput, OofCandidates, OofPositioningArea, Overflow,
    RequestedAxis, RunMode, SizingMode,
};

use super::place::{align_item_axis, grid_child_baseline};
use super::{finite_or_zero, finite_pos_or_zero};

#[derive(Debug, Clone)]
pub(crate) struct UniformResumeState {
    pub(super) node: SlotId,
    pub(super) child_start: u32,
    pub(super) sig: UniformGridSig,
    pub(super) col_w: f32,
    pub(super) row_h: f32,
    pub(super) col_origin: f32,
    pub(super) row_origin: f32,
    pub(super) col_step: f32,
    pub(super) row_step: f32,
    pub(super) outer_w: f32,
    pub(super) outer_h: f32,
    pub(super) pad: Rect<f32>,
    pub(super) border: Rect<f32>,
    pub(super) is_scroll: bool,
    pub(super) incremental_len: u8,
    pub(super) incremental_base: u32,
    pub(super) is_incremental: bool,
    pub(super) cursor: u32,
    pub(super) waiting: bool,
    pub(super) overflow: OverflowEdges,
    pub(super) contrib_base: u32,
    pub(super) first_baseline: Option<f32>,
    pub(super) oof_candidates: OofCandidates,
}

pub(super) enum UniformAttempt {
    Entered(Option<UniformResumeState>, StepOutcome),
    Fallback { has_oof: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirtyValidation {
    Valid,
    OutOfBounds,
    Invalid { has_oof: bool },
}

enum CacheCheck {
    IncrementalValid { newly_validated: bool },
    FullValid,
    Invalid { has_oof: bool },
}

struct UniformHeader {
    sig: UniformGridSig,
    cols: usize,
    col_w: f32,
    rows: usize,
    row_h: f32,
    gap_w: f32,
    gap_h: f32,
    tracks_w: f32,
    tracks_h: f32,
    pad: Rect<f32>,
    border: Rect<f32>,
    inset: Rect<f32>,
    inset_sum: Size<f32>,
    outer_w: f32,
    outer_h: f32,
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn is_valid_uniform_child(cs: &LayoutStyle) -> bool {
    is_uniform_grid_child(cs)
        && !cs.align_self().is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
}

#[cold]
#[inline(never)]
fn evict_uniform_grid(store: &mut LayoutStore, key: u64) {
    store.remove_uniform_grid(key);
}

#[inline]
fn has_oof_from(kids: &[u32], styles: &[LayoutStyle], from: usize) -> bool {
    kids[from..].iter().any(|&c| styles[c as usize].position().is_out_of_flow())
}

#[inline]
fn validate_dirty_slice(kids: &[u32], styles: &[LayoutStyle], dirty: &[u32]) -> DirtyValidation {
    let count = kids.len();
    for (di, &ord) in dirty.iter().enumerate() {
        let oi = ord as usize;
        if oi >= count {
            return DirtyValidation::OutOfBounds;
        }
        if !is_valid_uniform_child(&styles[kids[oi] as usize]) {
            // Clean ordinals and `dirty[..di]` are already proven non-OOF; scan only `dirty[di..]`.
            for &rem in &dirty[di..] {
                let ri = rem as usize;
                if ri >= count {
                    return DirtyValidation::Invalid { has_oof: has_oof_from(kids, styles, 0) };
                }
                if styles[kids[ri] as usize].position().is_out_of_flow() {
                    return DirtyValidation::Invalid { has_oof: true };
                }
            }
            return DirtyValidation::Invalid { has_oof: false };
        }
    }
    DirtyValidation::Valid
}

#[inline]
fn validate_all_children(kids: &[u32], styles: &[LayoutStyle]) -> Option<bool> {
    for (k, &child) in kids.iter().enumerate() {
        if !is_valid_uniform_child(&styles[child as usize]) {
            // `kids[..k]` passed `is_valid_uniform_child`, which strictly implies `!is_out_of_flow()`.
            return Some(has_oof_from(kids, styles, k));
        }
    }
    None
}

#[inline]
fn check_cached_children(
    ug: &UniformGridCache,
    kids: &[u32],
    styles: &[LayoutStyle],
) -> CacheCheck {
    if ug.sig.child_count == kids.len() {
        if ug.dirty.all_children_validated() {
            return CacheCheck::IncrementalValid { newly_validated: false };
        }
        if let Some(dirty_slice) = ug.dirty.dirty_slice() {
            match validate_dirty_slice(kids, styles, dirty_slice) {
                DirtyValidation::Valid => {
                    return CacheCheck::IncrementalValid { newly_validated: true };
                }
                DirtyValidation::Invalid { has_oof } => {
                    return CacheCheck::Invalid { has_oof };
                }
                DirtyValidation::OutOfBounds => {}
            }
        }
    }
    match validate_all_children(kids, styles) {
        None => CacheCheck::FullValid,
        Some(has_oof) => CacheCheck::Invalid { has_oof },
    }
}

pub(super) fn scan_cached_oof_children(
    store: &mut LayoutStore,
    key: u64,
    start: usize,
    len: usize,
    evict_prevalidated: bool,
) -> bool {
    if len == 0 {
        return false;
    }
    let (has_oof, evict) = {
        let kids = &store.curr_children[start..start + len];
        let styles = &store.styles;
        if !store.uniform_grids.is_empty()
            && let Some(ug) = store.uniform_grids.get(&key)
        {
            if ug.sig.child_count == len && ug.dirty.all_children_validated() {
                (false, evict_prevalidated && ug.dirty.is_prevalidated())
            } else if ug.sig.child_count == len
                && let Some(dirty) = ug.dirty.dirty_slice()
            {
                let mut found = None;
                for &ord in dirty {
                    let oi = ord as usize;
                    if oi >= len {
                        found = Some((has_oof_from(kids, styles, 0), true));
                        break;
                    }
                    if styles[kids[oi] as usize].position().is_out_of_flow() {
                        found = Some((true, true));
                        break;
                    }
                }
                found.unwrap_or((false, false))
            } else {
                let oof = has_oof_from(kids, styles, 0);
                (oof, oof)
            }
        } else {
            (has_oof_from(kids, styles, 0), false)
        }
    };
    if evict {
        evict_uniform_grid(store, key);
    }
    has_oof
}

fn resolve_uniform_header(
    st: &LayoutStyle,
    inputs: LayoutInput,
    count: usize,
) -> Option<UniformHeader> {
    if !is_uniform_grid_container(st) {
        return None;
    }
    let gs = st.grid_style()?;
    let flow = st.grid_auto_flow();
    let pad = st.padding().resolve_or_zero(inputs.parent_size.width).map(finite_or_zero);
    let border = st.border().resolve_or_zero(inputs.parent_size.width).map(finite_or_zero);
    let inset = (pad + border).map(finite_or_zero);
    let inset_sum = inset.sum_axes().map(finite_or_zero);
    let known = inputs.known_dimensions;
    let inner_w = known.width.map(|w| (w - inset_sum.width).max(0.0));
    let inner_h = known.height.map(|h| (h - inset_sum.height).max(0.0));
    let gap_w_raw = st.gap().width.into_raw();
    let gap_h_raw = st.gap().height.into_raw();
    if (gap_w_raw.is_percent() && inner_w.is_none()) || (gap_h_raw.is_percent() && inner_h.is_none()) {
        return None;
    }
    let gap_w = gap_w_raw.resolve_or_zero(inner_w).max(0.0);
    let gap_h = gap_h_raw.resolve_or_zero(inner_h).max(0.0);
    let auto_c = inspect_uniform_auto(gs.auto_cols())?;
    let auto_r = inspect_uniform_auto(gs.auto_rows())?;
    let (cols, col_w, rows, row_h) = if flow.is_row() {
        let (ec, cw) = inspect_uniform_axis(gs.cols.as_ref())??;
        let ec = ec.min(MAX_GRID_TRACKS);
        let needed_r = count.div_ceil(ec);
        let (er, rh) = match inspect_uniform_axis(gs.rows.as_ref())? {
            Some((r, h)) => {
                let r = r.min(MAX_GRID_TRACKS);
                if r >= needed_r { (r, h) } else if auto_r == Some(h) { (needed_r, h) } else { return None }
            }
            None => (needed_r, auto_r?),
        };
        (ec, cw, er, rh)
    } else {
        let (er, rh) = inspect_uniform_axis(gs.rows.as_ref())??;
        let er = er.min(MAX_GRID_TRACKS);
        let needed_c = count.div_ceil(er);
        let (ec, cw) = match inspect_uniform_axis(gs.cols.as_ref())? {
            Some((c, w)) => {
                let c = c.min(MAX_GRID_TRACKS);
                if c >= needed_c { (c, w) } else if auto_c == Some(w) { (needed_c, w) } else { return None }
            }
            None => (needed_c, auto_c?),
        };
        (ec, cw, er, rh)
    };
    let tracks_w = cols as f32 * col_w + sum_axis_gaps(gap_w, cols);
    let tracks_h = rows as f32 * row_h + sum_axis_gaps(gap_h, rows);
    let min_sz = st.min_size().maybe_resolve(inputs.parent_size);
    let max_sz = st.max_size().maybe_resolve(inputs.parent_size);
    let outer_w = super::resolve_outer_axis(known.width, tracks_w, inset_sum.width, min_sz.width, max_sz.width);
    let outer_h = super::resolve_outer_axis(known.height, tracks_h, inset_sum.height, min_sz.height, max_sz.height);
    let sig = UniformGridSig {
        child_count: count,
        cols: cols as u32,
        rows: rows as u32,
        col_w_bits: col_w.to_bits(),
        row_h_bits: row_h.to_bits(),
        gap_w_bits: gap_w.to_bits(),
        gap_h_bits: gap_h.to_bits(),
        pad_bits: rect_bits(pad),
        border_bits: rect_bits(border),
        outer_w_bits: outer_w.to_bits(),
        outer_h_bits: outer_h.to_bits(),
        align_items: st.align_items(),
        justify_items: st.justify_items(),
        align_content: st.align_content(),
        justify_content: st.justify_content(),
        flow,
    };
    Some(UniformHeader {
        sig,
        cols,
        col_w,
        rows,
        row_h,
        gap_w,
        gap_h,
        tracks_w,
        tracks_h,
        pad,
        border,
        inset,
        inset_sum,
        outer_w,
        outer_h,
    })
}

fn enter_compute_size(
    store: &mut LayoutStore,
    node_key: u64,
    c_start_us: usize,
    count: usize,
    hdr: &UniformHeader,
) -> UniformAttempt {
    enum ComputePlan {
        Entered(Option<UniformGridCache>),
        InsertPrevalidated,
        Fallback { has_oof: bool, evict: bool },
    }
    let needs_undo = store.uniform_grid_needs_undo(node_key);
    let plan = {
        let kids = &store.curr_children[c_start_us..c_start_us + count];
        let styles = &store.styles;
        if !store.uniform_grids.is_empty()
            && let Some(ug) = store.uniform_grids.get_mut(&node_key)
        {
            match check_cached_children(ug, kids, styles) {
                CacheCheck::IncrementalValid { newly_validated } => {
                    let prev = if newly_validated {
                        let snap = needs_undo.then(|| ug.clone());
                        ug.dirty.mark_validated();
                        snap
                    } else {
                        None
                    };
                    ComputePlan::Entered(prev)
                }
                CacheCheck::FullValid => {
                    let prev = needs_undo.then(|| ug.clone());
                    ug.reset_prevalidated(hdr.sig);
                    ComputePlan::Entered(prev)
                }
                CacheCheck::Invalid { has_oof } => ComputePlan::Fallback { has_oof, evict: true },
            }
        } else {
            match validate_all_children(kids, styles) {
                None => ComputePlan::InsertPrevalidated,
                Some(has_oof) => ComputePlan::Fallback { has_oof, evict: false },
            }
        }
    };
    match plan {
        ComputePlan::Entered(prev) => {
            if let Some(prev) = prev {
                store.record_uniform_grid_undo(node_key, Some(prev));
            }
        }
        ComputePlan::InsertPrevalidated => {
            store.insert_uniform_grid(node_key, UniformGridCache::prevalidated(hdr.sig));
        }
        ComputePlan::Fallback { has_oof, evict } => {
            if evict {
                evict_uniform_grid(store, node_key);
            }
            return UniformAttempt::Fallback { has_oof };
        }
    }
    UniformAttempt::Entered(
        None,
        StepOutcome::Done(LayoutOutput::from_outer_size(Size {
            width: hdr.outer_w,
            height: hdr.outer_h,
        })),
    )
}

pub(super) fn try_enter_uniform_grid(
    solver: &mut LayoutSolver<'_, '_>,
    node: SlotId,
    inputs: LayoutInput,
) -> UniformAttempt {
    let idx = node.0 as usize;
    let m = solver.store.meta[idx];
    let c_start = m.child_start;
    let c_start_us = c_start as usize;
    let count = m.child_len() as usize;
    if count == 0 {
        return UniformAttempt::Fallback { has_oof: false };
    }
    let node_key = node.0 as u64;
    if solver.store.scratch.baseline_probe_depth != 0 {
        let has_oof = scan_cached_oof_children(solver.store, node_key, c_start_us, count, false);
        return UniformAttempt::Fallback { has_oof };
    }
    let is_compute = inputs.run_mode == RunMode::ComputeSize;
    let Some(hdr) = resolve_uniform_header(&solver.store.styles[idx], inputs, count) else {
        let has_oof = scan_cached_oof_children(solver.store, node_key, c_start_us, count, !is_compute);
        return UniformAttempt::Fallback { has_oof };
    };
    let sig = hdr.sig;
    if is_compute {
        return enter_compute_size(solver.store, node_key, c_start_us, count, &hdr);
    }

    // Bail out on space-between/around/evenly (step != track + gap) or baseline alignment.
    let is_uniform_align = |a: AlignContent| !matches!(
        a.keyword(),
        AlignContentKeyword::SpaceBetween | AlignContentKeyword::SpaceAround | AlignContentKeyword::SpaceEvenly
    );
    if !is_uniform_align(sig.align_content)
        || !is_uniform_align(sig.justify_content)
        || sig.align_items.keyword == AlignItemsKeyword::Baseline
    {
        let has_oof = scan_cached_oof_children(solver.store, node_key, c_start_us, count, true);
        return UniformAttempt::Fallback { has_oof };
    }

    enum LayoutPlan {
        Incremental {
            origin_step: (f32, f32, f32, f32),
            overflow: OverflowEdges,
            first_baseline: Option<f32>,
            base: u32,
            len: u8,
        },
        Full,
        Fallback { has_oof: bool, evict: bool },
    }
    let plan = {
        let store = &mut *solver.store;
        let kids = &store.curr_children[c_start_us..c_start_us + count];
        let styles = &store.styles;
        if !store.uniform_grids.is_empty()
            && let Some(ug) = store.uniform_grids.get(&node_key)
        {
            match check_cached_children(ug, kids, styles) {
                CacheCheck::IncrementalValid { .. } => {
                    if ug.sig == sig
                        && ug.overflow.finite
                        && let Some(dirty_slice) = ug.dirty.dirty_slice()
                    {
                        let len = dirty_slice.len().min(MAX_UNIFORM_GRID_DIRTY);
                        let base = store.scratch.uniform_dirty_indices.len() as u32;
                        store.scratch.uniform_dirty_indices.extend_from_slice(&dirty_slice[..len]);
                        LayoutPlan::Incremental {
                            origin_step: (ug.col_origin, ug.row_origin, ug.col_step, ug.row_step),
                            overflow: ug.overflow,
                            first_baseline: ug.first_baseline,
                            base,
                            len: len as u8,
                        }
                    } else {
                        LayoutPlan::Full
                    }
                }
                CacheCheck::FullValid => LayoutPlan::Full,
                CacheCheck::Invalid { has_oof } => LayoutPlan::Fallback { has_oof, evict: true },
            }
        } else {
            match validate_all_children(kids, styles) {
                None => LayoutPlan::Full,
                Some(has_oof) => LayoutPlan::Fallback { has_oof, evict: false },
            }
        }
    };

    let ((col_origin, row_origin, col_step, row_step), is_incremental, incremental_base, incremental_len, overflow, first_baseline) = match plan {
        LayoutPlan::Fallback { has_oof, evict } => {
            if evict {
                evict_uniform_grid(solver.store, node_key);
            }
            return UniformAttempt::Fallback { has_oof };
        }
        LayoutPlan::Incremental { origin_step, overflow, first_baseline, base, len } => {
            (origin_step, true, base, len, overflow, first_baseline)
        }
        LayoutPlan::Full => {
            let eff_iw = (hdr.outer_w - hdr.inset_sum.width).max(0.0);
            let eff_ih = (hdr.outer_h - hdr.inset_sum.height).max(0.0);
            let jc = match sig.justify_content.keyword() { AlignContentKeyword::Normal => AlignContent::START, _ => sig.justify_content };
            let ac = match sig.align_content.keyword() { AlignContentKeyword::Normal => AlignContent::START, _ => sig.align_content };
            let co = hdr.inset.left + compute_alignment_offset(eff_iw - hdr.tracks_w, hdr.cols, 0.0, apply_alignment_fallback(eff_iw - hdr.tracks_w, hdr.cols, jc), false, true);
            let ro = hdr.inset.top + compute_alignment_offset(eff_ih - hdr.tracks_h, hdr.rows, 0.0, apply_alignment_fallback(eff_ih - hdr.tracks_h, hdr.rows, ac), false, true);
            ((co, ro, hdr.col_w + hdr.gap_w, hdr.row_h + hdr.gap_h), false, 0, 0, OverflowEdges::new(), None)
        }
    };
    let ov = solver.store.styles[idx].overflow();
    let is_scroll = ov.x.is_scroll_container() || ov.y.is_scroll_container();
    let mut state = UniformResumeState {
        node,
        child_start: c_start,
        sig,
        col_w: hdr.col_w,
        row_h: hdr.row_h,
        col_origin,
        row_origin,
        col_step,
        row_step,
        outer_w: hdr.outer_w,
        outer_h: hdr.outer_h,
        pad: hdr.pad,
        border: hdr.border,
        is_scroll,
        incremental_len,
        incremental_base,
        is_incremental,
        cursor: 0,
        waiting: false,
        overflow,
        contrib_base: solver.store.scratch.uniform_contribs.len() as u32,
        first_baseline,
        oof_candidates: OofCandidates::new(),
    };
    match step_uniform_grid(solver, &mut state, None) {
        done @ StepOutcome::Done(_) => UniformAttempt::Entered(None, done),
        push @ (StepOutcome::PushChild { .. } | StepOutcome::PushUncachedChild { .. }) => {
            UniformAttempt::Entered(Some(state), push)
        }
    }
}

pub(super) fn step_uniform_grid(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut UniformResumeState,
    mut child_out: Option<LayoutOutput>,
) -> StepOutcome {
    let area_size = Size { width: s.col_w, height: s.row_h };
    loop {
    let limit = if s.is_incremental { s.incremental_len as u32 } else { s.sig.child_count as u32 };
    while s.cursor < limit {
        let ord = if s.is_incremental {
            solver.store.scratch.uniform_dirty_indices[s.incremental_base as usize + s.cursor as usize]
        } else {
            s.cursor
        };
        let child = SlotId(solver.store.curr_children[(s.child_start + ord) as usize]);
        let ci = child.0 as usize;
        let (col, row) = if s.sig.flow.is_row() {
            (ord % s.sig.cols, ord / s.sig.cols)
        } else {
            (ord / s.sig.rows, ord % s.sig.rows)
        };
        let area = Rect {
            left: s.col_origin + col as f32 * s.col_step,
            top: s.row_origin + row as f32 * s.row_step,
            right: s.col_origin + col as f32 * s.col_step + s.col_w,
            bottom: s.row_origin + row as f32 * s.row_step + s.row_h,
        };
        let (cpad, cborder, margin, known, min_sz, max_sz, align_h, align_v, pos, ins_h, ins_v, cov, contain, sw) = {
            let cs = &solver.store.styles[ci];
            let cpad = cs.padding().resolve_or_zero(Some(s.col_w)).map(finite_or_zero);
            let cborder = cs.border().resolve_or_zero(Some(s.col_w)).map(finite_or_zero);
            let finite = |v: Option<f32>| v.filter(|x| x.is_finite());
            let pb = (cpad + cborder).sum_axes().map(finite_or_zero);
            let adj = if cs.box_sizing() == BoxSizing::ContentBox { pb } else { Size::ZERO };
            let inh = cs.size().maybe_resolve(area_size).maybe_add(adj).map(finite);
            let min_sz = cs.min_size().maybe_resolve(area_size).maybe_add(adj).map(finite).or(pb.map(Some)).maybe_max(pb);
            let max_sz = cs.max_size().maybe_resolve(area_size).maybe_add(adj).map(finite);
            let js = cs.justify_self().unwrap_or(s.sig.justify_items);
            let as_ = cs.align_self().unwrap_or(s.sig.align_items);
            let ah = match js.keyword { AlignItemsKeyword::Normal => if inh.width.is_some() { AlignSelf::START } else { AlignSelf::STRETCH }, _ => js };
            let av = match as_.keyword { AlignItemsKeyword::Normal => if inh.height.is_some() { AlignSelf::START } else { AlignSelf::STRETCH }, _ => as_ };
            let margin = cs.margin().map(|m| m.resolve_to_option(Some(s.col_w)).map(finite_or_zero));
            let amw = finite_or_zero(s.col_w.maybe_sub(margin.left).maybe_sub(margin.right)).max(0.0);
            let amh = finite_or_zero(s.row_h.maybe_sub(margin.top).maybe_sub(margin.bottom)).max(0.0);
            let w = inh.width.or_else(|| (margin.left.is_some() && margin.right.is_some() && ah.keyword == AlignItemsKeyword::Stretch).then_some(amw));
            let h = inh.height.or_else(|| (margin.top.is_some() && margin.bottom.is_some() && av.keyword == AlignItemsKeyword::Stretch).then_some(amh));
            let known = Size { width: w, height: h }.map(finite).maybe_clamp(min_sz, max_sz);
            let ins = cs.inset();
            let ih = ins.horizontal_components().map(|v| v.resolve_to_option(Some(s.col_w)).map(finite_or_zero));
            let iv = ins.vertical_components().map(|v| v.resolve_to_option(Some(s.row_h)).map(finite_or_zero));
            let sw = finite_pos_or_zero(cs.scrollbar_width());
            (cpad, cborder, margin, known, min_sz, max_sz, ah, av, cs.position(), ih, iv, cs.overflow(), cs.contain(), sw)
        };
        let mut lo = if s.waiting {
            s.waiting = false;
            child_out.take().expect("uniform grid child")
        } else {
            let inp = LayoutInput {
                run_mode: RunMode::PerformLayout,
                sizing_mode: SizingMode::InherentSize,
                axis: RequestedAxis::Both,
                known_dimensions: known,
                known_dimensions_are_definite: Size { width: true, height: true },
                parent_size: area_size.map(Some),
                available_space: Size {
                    width: AvailableSpace::Definite(finite_or_zero(s.col_w.maybe_sub(margin.left).maybe_sub(margin.right)).max(0.0)),
                    height: AvailableSpace::Definite(finite_or_zero(s.row_h.maybe_sub(margin.top).maybe_sub(margin.bottom)).max(0.0)),
                },
                vertical_margins_are_collapsible: Line::FALSE,
            };
            if let Some(out) = solver.try_eval_immediate(child, inp, false) {
                out
            } else {
                s.waiting = true;
                return StepOutcome::PushChild { slot: child, input: inp, round_for_parent: false };
            }
        };
        let lo_sz = lo.size.map(|v| if v.is_finite() { v } else { 0.0 });
        let sz = known.unwrap_or(lo_sz).maybe_clamp(min_sz, max_sz);
        let (x, _, xm) = align_item_axis(area.horizontal_components(), align_h, sz.width, pos, ins_h, margin.horizontal_components(), 0.0);
        let (y, y_no_rel, ym) = align_item_axis(area.vertical_components(), align_v, sz.height, pos, ins_v, margin.vertical_components(), 0.0);
        if ord == 0 {
            s.first_baseline = Some(y_no_rel + grid_child_baseline(lo.baselines.first, sz.height, cov.y));
        }
        let mut item_cands = lo.oof_candidates.take();
        if !item_cands.is_empty() {
            item_cands.translate(Point { x, y });
            s.oof_candidates.append(&mut item_cands);
        }
        solver.store.set_box_layout(
            ci,
            &Layout {
                order: ord,
                location: Point { x, y },
                size: sz,
                scrollable_overflow_rect: lo.scrollable_overflow_rect,
                scrollbar_size: Size {
                    width: if cov.y == Overflow::Scroll { sw } else { 0.0 },
                    height: if cov.x == Overflow::Scroll { sw } else { 0.0 },
                },
                padding: cpad,
                border: cborder,
                margin: Rect { left: xm.start, right: xm.end, top: ym.start, bottom: ym.end },
            },
        );
        let contrib = compute_scrollable_overflow_contribution(
            Point { x: x - s.border.left, y: y - s.border.top },
            sz,
            lo.scrollable_overflow_rect,
            cov,
            contain,
            s.is_scroll,
        );
        if s.is_incremental {
            solver.store.scratch.uniform_contribs.push((ord, contrib));
        } else {
            s.overflow.push_full(ord, contrib);
        }
        s.cursor += 1;
    }
    if s.is_incremental {
        let cb = s.contrib_base as usize;
        let ok = s.overflow.apply_incremental(&solver.store.scratch.uniform_contribs[cb..]);
        solver.store.scratch.uniform_contribs.truncate(cb);
        solver.store.scratch.uniform_dirty_indices.truncate(s.incremental_base as usize);
        if !ok {
            // A dirty cell shrank an active boundary or became non-finite: rescan all cells cleanly.
            s.is_incremental = false;
            s.cursor = 0;
            s.overflow = OverflowEdges::new();
            s.first_baseline = None;
            s.oof_candidates = OofCandidates::new();
            continue;
        }
    }
    let node_key = s.node.0 as u64;
    if s.oof_candidates.is_empty() && s.overflow.finite {
        solver.store.insert_uniform_grid(
            node_key,
            UniformGridCache {
                sig: s.sig,
                col_origin: s.col_origin,
                row_origin: s.row_origin,
                col_step: s.col_step,
                row_step: s.row_step,
                first_baseline: s.first_baseline,
                overflow: s.overflow,
                is_scroll_container: s.is_scroll,
                dirty: UniformDirtyState::Clean,
            },
        );
    } else if !solver.store.uniform_grids.is_empty() {
        evict_uniform_grid(solver.store, node_key);
    }
    let mut ov_rect = s.overflow.rect;
    if s.is_scroll {
        ov_rect.right += s.pad.right;
        ov_rect.bottom += s.pad.bottom;
    }
    let size = Size { width: s.outer_w, height: s.outer_h };
    let mut out = LayoutOutput::from_sizes_and_baselines(size, ov_rect, Baselines::from_first(s.first_baseline));
    out.oof_candidates = core::mem::take(&mut s.oof_candidates);
    out.oof_positioning_area = Some(OofPositioningArea {
        size: size - s.border.sum_axes(),
        offset: Point { x: s.border.left, y: s.border.top },
    });
    return StepOutcome::Done(out);
    }
}

#[cfg(test)]
#[path = "uniform_fast_tests.rs"]
mod uniform_fast_tests;
