//! Iterative `O(dirty)` uniform fixed-track CSS Grid fast path.

use crate::geom::{AvailableSpace, Line, MaybeMath, MaybeResolve, Point, Rect, ResolveOrZero, Size};
use crate::length::{CompactLength, MAX_GRID_TRACKS};
use crate::scratch::{
    apply_alignment_fallback, compute_alignment_offset, compute_scrollable_overflow_contribution,
    sum_axis_gaps,
};
use crate::solver::{LayoutSolver, StepOutcome};
use crate::store::{SlotId, SlotMeta};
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
    pub(super) incremental_indices: [u32; MAX_UNIFORM_GRID_DIRTY],
    pub(super) is_incremental: bool,
    pub(super) cursor: u32,
    pub(super) waiting: bool,
    pub(super) overflow: OverflowEdges,
    pub(super) contrib_base: u32,
    pub(super) first_baseline: Option<f32>,
    pub(super) oof_candidates: OofCandidates,
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn is_valid_uniform_child(cs: &LayoutStyle) -> bool {
    is_uniform_grid_child(cs)
        && !cs.align_self().is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn fixed_non_neg_len(r: CompactLength) -> Option<f32> {
    (r.tag() == CompactLength::LENGTH_TAG)
        .then(|| r.value())
        .filter(|&v| v >= 0.0 && !v.is_sign_negative() && v.is_finite())
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn definite_uniform_child_height(cs: &LayoutStyle, has_ctx: bool) -> Option<f32> {
    if has_ctx
        || !is_valid_uniform_child(cs)
        || cs.box_sizing() != BoxSizing::BorderBox
        || cs.is_replaced()
        || cs.is_compressible_replaced()
        || cs.scrollbar_width() != 0.0
        || !cs.min_size().height.is_auto()
        || !cs.max_size().height.is_auto()
    {
        return None;
    }
    let m = cs.margin();
    if fixed_non_neg_len(m.top.into_raw()) != Some(0.0)
        || fixed_non_neg_len(m.bottom.into_raw()) != Some(0.0)
    {
        return None;
    }
    let h = fixed_non_neg_len(cs.size().height.into_raw())?;
    let (p, b) = (cs.padding(), cs.border());
    let pb_h = fixed_non_neg_len(p.top.into_raw())?
        + fixed_non_neg_len(b.top.into_raw())?
        + fixed_non_neg_len(p.bottom.into_raw())?
        + fixed_non_neg_len(b.bottom.into_raw())?;
    (h >= pb_h).then_some(h)
}

fn infer_uniform_auto_row_h(
    styles: &[LayoutStyle],
    meta: &[SlotMeta],
    curr_children: &[u32],
    cached: Option<&UniformGridCache>,
    c_start: u32,
    count: usize,
) -> Option<f32> {
    let start = c_start as usize;
    if let Some(ug) = cached
        && ug.sig.child_count == count
        && ug.sig.flow.is_row()
        && let Some(dirty_slice) = ug.dirty.dirty_slice()
    {
        let cand_h = f32::from_bits(ug.sig.row_h_bits);
        if cand_h.is_finite() && cand_h >= 0.0 && !cand_h.is_sign_negative() {
            let mut in_bounds = true;
            let mut all_match = true;
            for &ord in dirty_slice {
                if (ord as usize) >= count {
                    in_bounds = false;
                    break;
                }
                let ci = curr_children[start + ord as usize] as usize;
                let Some(h) = definite_uniform_child_height(&styles[ci], meta[ci].has_context()) else {
                    return None;
                };
                if h.to_bits() != ug.sig.row_h_bits {
                    if dirty_slice.len() < count {
                        return None;
                    }
                    all_match = false;
                }
            }
            if in_bounds && all_match {
                return Some(cand_h);
            }
        }
    }
    let first_ci = curr_children[start] as usize;
    let first_h = definite_uniform_child_height(&styles[first_ci], meta[first_ci].has_context())?;
    let first_bits = first_h.to_bits();
    for &raw_ci in &curr_children[start + 1..start + count] {
        let ci = raw_ci as usize;
        if definite_uniform_child_height(&styles[ci], meta[ci].has_context())
            .is_none_or(|h| h.to_bits() != first_bits)
        {
            return None;
        }
    }
    Some(first_h)
}

pub(super) fn try_enter_uniform_grid(
    solver: &mut LayoutSolver<'_, '_>,
    node: SlotId,
    inputs: LayoutInput,
) -> Option<(Option<UniformResumeState>, StepOutcome)> {
    let idx = node.0 as usize;
    let st = &solver.store.styles[idx];
    if !is_uniform_grid_container(st) {
        return None;
    }
    let gs = st.grid_style()?;
    let flow = st.grid_auto_flow();
    let m = solver.store.meta[idx];
    let c_start = m.child_start;
    let count = m.child_len() as usize;
    if count == 0 {
        return None;
    }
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

    let node_key = node.0 as u64;
    let min_sz = st.min_size().maybe_resolve(inputs.parent_size);
    let max_sz = st.max_size().maybe_resolve(inputs.parent_size);
    let min_h_is_auto = st.min_size().height.is_auto();
    let max_h_is_auto = st.max_size().height.is_auto();
    let align_items = st.align_items();
    let justify_items = st.justify_items();
    let align_content = st.align_content();
    let justify_content = st.justify_content();
    let auto_c = inspect_uniform_auto(gs.auto_cols())?;
    let auto_r = inspect_uniform_auto(gs.auto_rows())?;
    let mut children_validated = false;
    let (cols, col_w, rows, row_h) = if flow.is_row() {
        let (ec, cw) = inspect_uniform_axis(gs.cols.as_ref())??;
        let ec = ec.min(MAX_GRID_TRACKS);
        let needed_r = count.div_ceil(ec);
        let (er, rh) = match inspect_uniform_axis(gs.rows.as_ref())? {
            Some((r, h)) => {
                let r = r.min(MAX_GRID_TRACKS);
                if r >= needed_r {
                    (r, h)
                } else if auto_r == Some(h) {
                    (needed_r, h)
                } else {
                    return None;
                }
            }
            None => match auto_r {
                Some(h) => (needed_r, h),
                None => {
                    // Infer uniform implicit row height when every child is a non-measured,
                    // definite-height BorderBox item and auto tracks cannot stretch vertically
                    // (avoiding stale container `grid_auto_rows` across variable-height remounts).
                    let may_stretch_h = matches!(
                        align_content.keyword(),
                        AlignContentKeyword::Normal | AlignContentKeyword::Stretch
                    ) && (known.height.is_some()
                        || (!min_h_is_auto && min_sz.height.is_none_or(|mh| !mh.is_finite() || mh > 0.0)));
                    if needed_r > MAX_GRID_TRACKS
                        || align_items.keyword == AlignItemsKeyword::Baseline
                        || may_stretch_h
                        || !max_h_is_auto
                    {
                        if !solver.store.uniform_grids.is_empty() {
                            solver.store.uniform_grids.remove(&node_key);
                        }
                        return None;
                    }
                    let cached = (!solver.store.uniform_grids.is_empty())
                        .then(|| solver.store.uniform_grids.get(&node_key))
                        .flatten();
                    let inferred = infer_uniform_auto_row_h(
                        &solver.store.styles,
                        &solver.store.meta,
                        &solver.store.curr_children,
                        cached,
                        c_start,
                        count,
                    );
                    let Some(h) = inferred else {
                        if !solver.store.uniform_grids.is_empty() {
                            solver.store.uniform_grids.remove(&node_key);
                        }
                        return None;
                    };
                    children_validated = true;
                    (needed_r, h)
                }
            },
        };
        (ec, cw, er, rh)
    } else {
        let (er, rh) = inspect_uniform_axis(gs.rows.as_ref())??;
        let er = er.min(MAX_GRID_TRACKS);
        let needed_c = count.div_ceil(er);
        let (ec, cw) = match inspect_uniform_axis(gs.cols.as_ref())? {
            Some((c, w)) => {
                let c = c.min(MAX_GRID_TRACKS);
                if c >= needed_c {
                    (c, w)
                } else if auto_c == Some(w) {
                    (needed_c, w)
                } else {
                    return None;
                }
            }
            None => (needed_c, auto_c?),
        };
        (ec, cw, er, rh)
    };

    let tracks_w = cols as f32 * col_w + sum_axis_gaps(gap_w, cols);
    let tracks_h = rows as f32 * row_h + sum_axis_gaps(gap_h, rows);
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
        align_items,
        justify_items,
        align_content,
        justify_content,
        flow,
    };
    if inputs.run_mode == RunMode::ComputeSize {
        let mut validated = children_validated;
        let mut invalid = false;
        if !validated
            && let Some(ug) = solver.store.uniform_grids.get(&node_key)
            && ug.sig == sig
            && let Some(dirty_slice) = ug.dirty.dirty_slice()
        {
            let mut in_bounds = true;
            for &ord in dirty_slice {
                if (ord as usize) >= count {
                    in_bounds = false;
                    break;
                }
                let cs = &solver.store.styles[solver.store.curr_children[c_start as usize + ord as usize] as usize];
                if !is_valid_uniform_child(cs) {
                    invalid = true;
                    break;
                }
            }
            validated = in_bounds;
        }
        if !invalid && !validated {
            for k in 0..count {
                let cs = &solver.store.styles[solver.store.curr_children[c_start as usize + k] as usize];
                if !is_valid_uniform_child(cs) {
                    invalid = true;
                    break;
                }
            }
        }
        if invalid {
            if !solver.store.uniform_grids.is_empty() {
                solver.store.uniform_grids.remove(&node_key);
            }
            return None;
        }
        return Some((None, StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: outer_w, height: outer_h }))));
    }

    let eff_iw = (outer_w - inset_sum.width).max(0.0);
    let eff_ih = (outer_h - inset_sum.height).max(0.0);
    // Bail out on space-between/around/evenly (step != track + gap)
    let is_uniform_align = |a: AlignContent| !matches!(
        a.keyword(),
        AlignContentKeyword::SpaceBetween | AlignContentKeyword::SpaceAround | AlignContentKeyword::SpaceEvenly
    );
    if !is_uniform_align(align_content) || !is_uniform_align(justify_content) {
        return None;
    }
    let jc = match justify_content.keyword() { AlignContentKeyword::Normal => AlignContent::START, _ => justify_content };
    let ac = match align_content.keyword() { AlignContentKeyword::Normal => AlignContent::START, _ => align_content };
    let col_origin = inset.left + compute_alignment_offset(eff_iw - tracks_w, cols, 0.0, apply_alignment_fallback(eff_iw - tracks_w, cols, jc), false, true);
    let row_origin = inset.top + compute_alignment_offset(eff_ih - tracks_h, rows, 0.0, apply_alignment_fallback(eff_ih - tracks_h, rows, ac), false, true);

    let ov = st.overflow();
    let is_scroll = ov.x.is_scroll_container() || ov.y.is_scroll_container();

    if sig.align_items.keyword == AlignItemsKeyword::Baseline {
        return None;
    }

    if let Some(ug) = solver.store.uniform_grids.get(&node_key)
        && ug.sig == sig
        && ug.overflow.finite
        && let Some(dirty_slice) = ug.dirty.dirty_slice()
    {
        let mut ok = dirty_slice.iter().all(|&ord| (ord as usize) < count);
        if ok && !children_validated {
            for &ord in dirty_slice {
                let cs = &solver.store.styles[solver.store.curr_children[c_start as usize + ord as usize] as usize];
                if !is_valid_uniform_child(cs) {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            let mut indices = [0u32; MAX_UNIFORM_GRID_DIRTY];
            let len = dirty_slice.len().min(MAX_UNIFORM_GRID_DIRTY);
            indices[..len].copy_from_slice(&dirty_slice[..len]);
            let mut state = UniformResumeState {
                node,
                child_start: c_start,
                sig,
                col_w,
                row_h,
                col_origin: ug.col_origin,
                row_origin: ug.row_origin,
                col_step: ug.col_step,
                row_step: ug.row_step,
                outer_w,
                outer_h,
                pad,
                border,
                is_scroll,
                incremental_len: len as u8,
                incremental_indices: indices,
                is_incremental: true,
                cursor: 0,
                waiting: false,
                overflow: ug.overflow,
                contrib_base: solver.store.scratch.uniform_contribs.len() as u32,
                first_baseline: ug.first_baseline,
                oof_candidates: OofCandidates::new(),
            };
            return Some(match step_uniform_grid(solver, &mut state, None) {
                done @ StepOutcome::Done(_) => (None, done),
                push @ StepOutcome::PushChild { .. } => (Some(state), push),
            });
        }
    }

    // Validate all children for full uniform pass.
    if !children_validated {
        for k in 0..count {
            let cs = &solver.store.styles[solver.store.curr_children[c_start as usize + k] as usize];
            if !is_valid_uniform_child(cs) {
                solver.store.uniform_grids.remove(&node_key);
                return None;
            }
        }
    }

    let mut state = UniformResumeState {
        node,
        child_start: c_start,
        sig,
        col_w,
        row_h,
        col_origin,
        row_origin,
        col_step: col_w + gap_w,
        row_step: row_h + gap_h,
        outer_w,
        outer_h,
        pad,
        border,
        is_scroll,
        incremental_len: 0,
        incremental_indices: [0; MAX_UNIFORM_GRID_DIRTY],
        is_incremental: false,
        cursor: 0,
        waiting: false,
        overflow: OverflowEdges::new(),
        contrib_base: solver.store.scratch.uniform_contribs.len() as u32,
        first_baseline: None,
        oof_candidates: OofCandidates::new(),
    };
    Some(match step_uniform_grid(solver, &mut state, None) {
        done @ StepOutcome::Done(_) => (None, done),
        push @ StepOutcome::PushChild { .. } => (Some(state), push),
    })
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
        let ord = if s.is_incremental { s.incremental_indices[s.cursor as usize] } else { s.cursor };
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
        solver.store.uniform_grids.insert(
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
        solver.store.uniform_grids.remove(&node_key);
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