//! Iterative flex-basis resolution, automatic minimum sizing, line breaking, and container main sizing.

use crate::geom::{AvailableSpace, MaybeMath, MaybeResolve, Rect, Size};
use crate::length::Dimension;
use crate::scratch::{
    FlexLineRange, PointAxisExt, RectAxisExt, RectAxisSumExt, SizeAxisExt, SizingKeywordResolution,
    SolverScratch, dir_main_axis, overflow_auto_min, resolve_sizing_keyword, sum_axis_gaps,
};
use crate::solver::{LayoutSolver, StepOutcome};
use crate::store::SlotId;
use crate::types::{
    AlignItemsKeyword, AlignSelf, Display, FlexWrap, LayoutOutput, SizingMode,
};

use super::auto_height::subtree_height_monotonic;
use super::{AlgoConstants, BaseWait, FlexResumeState, FlexStep, measure_input};

/// Sub-pixel tolerance (in layout points) for flex line-breaking in [`collect_flex_lines`].
///
/// Matches the `1/256` slack (`FIT_SLACK`) used for text line wrapping: a wrapping flex container
/// sized to its own max-content width computes its outer size via `items.sum() + sum_axis_gaps +
/// inset` and is later laid out with `avail_main = outer - inset`, where `f32` rounding can leave
/// the line length a few ULPs above `avail_main`.
const FLEX_WRAP_SLACK: f32 = 1.0 / 256.0;

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn stretched_cross_size(
    c: &AlgoConstants,
    align_self: AlignSelf,
    cross_style: Dimension,
    margin_is_auto: Rect<bool>,
    margin_cross: f32,
    min_cross: Option<f32>,
    max_cross: Option<f32>,
) -> Option<f32> {
    let dir = c.dir;
    let cross_parent = c.node_inner_size.cross_axis(dir)?;
    if c.is_wrap
        || !c.has_definite_cross_size
        || align_self.keyword != AlignItemsKeyword::Stretch
        || !(cross_style.is_auto() || cross_style.is_stretch())
        || margin_is_auto.cross_start(dir)
        || margin_is_auto.cross_end(dir)
    {
        return None;
    }
    Some((cross_parent - margin_cross).max(0.0).maybe_clamp(min_cross, max_cross))
}

#[inline]
pub(super) fn child_cross_avail_and_known_dims(
    c: &AlgoConstants,
    avail: Size<AvailableSpace>,
    size: Size<Option<f32>>,
    size_style: Size<Dimension>,
    min_size: Size<Option<f32>>,
    max_size: Size<Option<f32>>,
    aspect: Option<f32>,
    align_self: AlignSelf,
    margin: Rect<f32>,
    margin_is_auto: Rect<bool>,
) -> (Size<Option<f32>>, Size<Option<f32>>, AvailableSpace, Size<Option<f32>>, bool) {
    let dir = c.dir;
    let cross_parent = c.node_inner_size.cross_axis(dir);
    let t_min = min_size.maybe_apply_aspect_ratio(aspect);
    let t_max = max_size.maybe_apply_aspect_ratio(aspect);
    let min_c = t_min.cross_axis(dir);
    let max_c = t_max.cross_axis(dir);
    let cross_avail = match avail.cross_axis(dir) {
        AvailableSpace::Definite(val) => AvailableSpace::Definite(
            (cross_parent.unwrap_or(val) - margin.cross_axis_sum(dir))
                .max(0.0)
                .maybe_clamp(min_c, max_c),
        ),
        AvailableSpace::MinContent => min_c.map_or(AvailableSpace::MinContent, AvailableSpace::Definite),
        AvailableSpace::MaxContent => max_c.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite),
    };
    let mut cross_def = size.cross_axis(dir).is_some();
    let mut ckd = size.with_main_axis(dir, None);
    ckd.set_cross_axis(dir, ckd.cross_axis(dir).maybe_clamp(min_c, max_c));
    if ckd.cross_axis(dir).is_none()
        && let Some(stretched) = stretched_cross_size(
            c,
            align_self,
            size_style.cross_axis(dir),
            margin_is_auto,
            margin.cross_axis_sum(dir),
            min_c,
            max_c,
        )
    {
        ckd.set_cross_axis(dir, Some(stretched));
        cross_def = true;
    }
    (t_min, t_max, cross_avail, ckd, cross_def)
}

pub(super) fn step_flex_base_size(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FlexResumeState,
    child_out: &mut Option<LayoutOutput>,
) -> Option<StepOutcome> {
    let c = &s.constants;
    let dir = c.dir;
    let main_axis = dir_main_axis(dir);
    let child_parent = Size::from_cross(dir, c.node_inner_size.cross_axis(dir));
    let pct_main = if c.known_main_size_is_definite { c.node_inner_size.main_axis(dir) } else { None };
    let item_end = s.item_end;

    loop {
        let FlexStep::Base { i, wait, main_avail, raw_flex_basis, flex_basis_is_definite, measured_avail } =
            &mut s.step
        else {
            unreachable!()
        };
        if *i >= item_end {
            return None;
        }
        let idx = *i as usize;
        let (node, size, size_style, fb_style, min_size, max_size, aspect, align_self, margin, m_auto, pad, border, overflow, content_box) = {
            let it = &solver.store.scratch.flex_items[idx];
            (it.node, it.size.to_option(), it.size_style, it.flex_basis_style, it.min_size.to_option(), it.max_size.to_option(), it.aspect_ratio.to_option(), it.align_self, it.margin, it.margin_is_auto(), it.padding, it.border, it.overflow, it.is_content_box())
        };
        let slot = SlotId::from_node(node);
        let (t_min, t_max, cross_avail, ckd, cross_def) = child_cross_avail_and_known_dims(
            c, s.available_space, size, size_style, min_size, max_size, aspect, align_self, margin, m_auto,
        );
        let pb_main = (pad + border).main_axis_sum(dir);

        if *wait == BaseWait::None {
            let adj = if content_box { pb_main } else { 0.0 };
            let fb_res = fb_style.maybe_resolve(pct_main).maybe_add(adj);
            *flex_basis_is_definite = false;
            *measured_avail = None;
            let resolved_now: Option<f32> = 'fb: {
                let main_sz = size.main_axis(dir);
                let stretch = pct_main.maybe_sub(margin.main_axis_sum(dir)).maybe_max(0.0);
                let kw_avail = if fb_style.is_content() {
                    None
                } else if fb_style.is_sizing_keyword() {
                    match resolve_sizing_keyword(fb_style, stretch, pct_main) {
                        Some(SizingKeywordResolution::Exact(sz)) => { *flex_basis_is_definite = true; break 'fb Some(sz); }
                        Some(SizingKeywordResolution::Measure(a)) => Some(a),
                        None => None,
                    }
                } else if let Some(fb) = fb_res.or(main_sz.filter(|_| fb_style.is_auto())) {
                    *flex_basis_is_definite = true;
                    break 'fb Some(fb);
                } else if fb_style.is_auto() {
                    match resolve_sizing_keyword(size_style.main_axis(dir), stretch, pct_main) {
                        Some(SizingKeywordResolution::Exact(sz)) => { *flex_basis_is_definite = true; break 'fb Some(sz); }
                        Some(SizingKeywordResolution::Measure(a)) => Some(a),
                        None => None,
                    }
                } else {
                    None
                };
                if cross_def && let (Some(ratio), Some(cross)) = (aspect, ckd.cross_axis(dir)) {
                    *flex_basis_is_definite = true;
                    break 'fb Some(if c.is_row { cross * ratio } else { cross / ratio });
                }
                let ma = kw_avail.unwrap_or(
                    if s.available_space.main_axis(dir) == AvailableSpace::MinContent {
                        AvailableSpace::MinContent
                    } else {
                        AvailableSpace::MaxContent
                    },
                );
                *main_avail = ma;
                *measured_avail = Some(ma);
                None
            };
            if let Some(val) = resolved_now {
                *raw_flex_basis = val;
            } else {
                let c_avail = Size::MAX_CONTENT.with_main_axis(dir, *main_avail).with_cross_axis(dir, cross_avail);
                let inp = measure_input(ckd, child_parent, c_avail, SizingMode::ContentSize, main_axis.into());
                if let Some(out) = solver.try_eval_immediate(slot, inp, s.in_whole_rows_col) {
                    *raw_flex_basis = out.size.get_abs(main_axis);
                } else {
                    *wait = BaseWait::Basis;
                    return Some(StepOutcome::PushUncachedChild { slot, input: inp, round_for_parent: s.in_whole_rows_col });
                }
            }
        } else if *wait == BaseWait::Basis {
            *raw_flex_basis = child_out.take().expect("basis output").size.get_abs(main_axis);
            *wait = BaseWait::None;
        }

        let flex_basis = raw_flex_basis.max(pb_main);
        let style_min_main = min_size.or(overflow.map(overflow_auto_min).into()).main_axis(dir);
        let resolved_min = if *wait == BaseWait::MinContent {
            let mc = child_out.take().expect("min-content output").size.get_abs(main_axis);
            *wait = BaseWait::None;
            mc.maybe_min(size.main_axis(dir)).maybe_min(t_max.main_axis(dir)).max(pb_main)
        } else {
            match style_min_main {
                Some(mm) => mm,
                None if *measured_avail == Some(AvailableSpace::MinContent) => {
                    raw_flex_basis.maybe_min(size.main_axis(dir)).maybe_min(t_max.main_axis(dir)).max(pb_main)
                }
                None if c.has_definite_main_size
                    && (size.main_axis(dir).is_some_and(|sz| sz <= flex_basis)
                        || (*measured_avail == Some(AvailableSpace::MaxContent)
                            && aspect.is_none()
                            && flex_basis.is_finite()
                            && t_max.main_axis(dir).is_none_or(|mx| mx >= flex_basis)
                            && (solver.store.meta[slot.0 as usize].child_len() == 0
                                || (c.is_column
                                    && !s.in_whole_rows_col
                                    && {
                                        let cs = &solver.store.styles[slot.0 as usize];
                                        cs.display() == Display::Flex
                                            && cs.flex_wrap() == FlexWrap::NoWrap
                                            && cs.aspect_ratio().is_none()
                                    }
                                    && subtree_height_monotonic(solver.store, slot))))) =>
                {
                    f32::NAN
                }
                None => {
                    let c_avail = Size::MIN_CONTENT.with_cross_axis(dir, cross_avail);
                    let inp = measure_input(ckd, child_parent, c_avail, SizingMode::ContentSize, main_axis.into());
                    if let Some(out) = solver.try_eval_immediate(slot, inp, s.in_whole_rows_col) {
                        out.size.get_abs(main_axis).maybe_min(size.main_axis(dir)).maybe_min(t_max.main_axis(dir)).max(pb_main)
                    } else {
                        *wait = BaseWait::MinContent;
                        return Some(StepOutcome::PushUncachedChild { slot, input: inp, round_for_parent: s.in_whole_rows_col });
                    }
                }
            }
        };

        let hyp_min = if resolved_min.is_nan() {
            pb_main.maybe_max(t_min.main_axis(dir))
        } else {
            resolved_min.maybe_max(t_min.main_axis(dir)).max(pb_main)
        };
        let hyp_inner = flex_basis.maybe_clamp(Some(hyp_min), t_max.main_axis(dir));
        let it = &mut solver.store.scratch.flex_items[idx];
        it.set_flex_basis_is_definite(*flex_basis_is_definite);
        it.flex_basis = flex_basis;
        it.inner_flex_basis = flex_basis - pb_main;
        it.resolved_minimum_main_size = resolved_min;
        it.hypothetical_inner_size.set_main_axis(dir, hyp_inner);
        it.hypothetical_outer_size.set_main_axis(dir, hyp_inner + margin.main_axis_sum(dir));
        *i += 1;
    }
}

pub(super) fn collect_flex_lines(
    c: &AlgoConstants,
    avail: Size<AvailableSpace>,
    scratch: &mut SolverScratch,
    item_base: usize,
    item_end: usize,
) {
    let dir = c.dir;
    if !c.is_wrap || !c.known_main_size_is_definite {
        scratch.flex_lines.push(FlexLineRange {
            start: item_base as u32,
            end: item_end as u32,
            cross_size: 0.0,
            offset_cross: 0.0,
        });
        return;
    }
    let main_avail = match c.max_size.main_axis(dir) {
        Some(max_sz) => AvailableSpace::Definite({
            let a = avail.main_axis(dir).into_option().unwrap_or(max_sz);
            let a = if c.has_definite_main_size { a } else { a.min(max_sz) };
            a.maybe_max(c.min_size.main_axis(dir))
        }),
        None if !c.is_row && !c.has_definite_main_size && avail.main_axis(dir).is_definite() => {
            AvailableSpace::MaxContent
        }
        None => avail.main_axis(dir),
    };
    match main_avail {
        AvailableSpace::MaxContent => {
            scratch.flex_lines.push(FlexLineRange {
                start: item_base as u32,
                end: item_end as u32,
                cross_size: 0.0,
                offset_cross: 0.0,
            });
        }
        AvailableSpace::MinContent => {
            scratch.flex_lines.reserve(item_end - item_base);
            for idx in item_base..item_end {
                scratch.flex_lines.push(FlexLineRange {
                    start: idx as u32,
                    end: (idx + 1) as u32,
                    cross_size: 0.0,
                    offset_cross: 0.0,
                });
            }
        }
        AvailableSpace::Definite(avail_main) => {
            let gap = c.gap.main_axis(dir);
            let items = &scratch.flex_items;
            let limit = avail_main + FLEX_WRAP_SLACK;
            let mut cursor = item_base;
            while cursor < item_end {
                let mut items_main = 0.0;
                let mut end = item_end;
                for idx in cursor..item_end {
                    items_main += items[idx].hypothetical_outer_size.main_axis(dir);
                    let len = items_main + sum_axis_gaps(gap, idx - cursor + 1);
                    if len > limit && idx != cursor {
                        end = idx;
                        break;
                    }
                }
                scratch.flex_lines.push(FlexLineRange {
                    start: cursor as u32,
                    end: end as u32,
                    cross_size: 0.0,
                    offset_cross: 0.0,
                });
                cursor = end;
            }
        }
    }
}

pub(super) fn try_resolve_container_main_sync(
    solver: &LayoutSolver<'_, '_>,
    s: &mut FlexResumeState,
) -> bool {
    let dir = s.constants.dir;
    let main_inset = s.constants.content_box_inset.main_axis_sum(dir);
    let lb = s.line_base as usize;
    let le = s.line_end as usize;
    let raw_outer = match s.available_space.main_axis(dir) {
        AvailableSpace::Definite(avail_main) => {
            let longest = longest_line_definite(
                &solver.store.scratch,
                lb,
                le,
                dir,
                s.constants.gap.main_axis(dir),
                avail_main,
            );
            let sz = longest + main_inset;
            if le - lb > 1 { sz.max(avail_main) } else { sz }
        }
        AvailableSpace::MinContent if s.constants.is_wrap => {
            longest_line_basis(&solver.store.scratch, lb, le, dir, s.constants.gap.main_axis(dir)) + main_inset
        }
        _ => return false,
    };
    commit_outer_main(&mut s.constants, raw_outer);
    true
}

#[inline]
fn item_basis_len(c: &crate::scratch::FlexItem, dir: crate::types::FlexDirection) -> f32 {
    let pb = (c.padding + c.border).main_axis_sum(dir);
    let mm = c.margin.main_axis_sum(dir);
    if c.flex_basis_is_definite() {
        (c.flex_basis.maybe_max(c.min_size.main_axis(dir).to_option()) + mm).max(pb)
    } else {
        c.flex_basis
            .maybe_clamp(c.min_size.main_axis(dir).to_option(), c.max_size.main_axis(dir).to_option())
            .max(pb)
            + mm
    }
}

#[inline]
fn longest_line_basis(sc: &SolverScratch, lb: usize, le: usize, dir: crate::types::FlexDirection, gap: f32) -> f32 {
    sc.flex_lines[lb..le]
        .iter()
        .map(|line| {
            let slice = &sc.flex_items[line.start as usize..line.end as usize];
            let total: f32 = slice.iter().map(|c| item_basis_len(c, dir)).sum();
            total + sum_axis_gaps(gap, slice.len())
        })
        .max_by(|a, b| a.total_cmp(b))
        .unwrap_or(0.0)
}

/// Computes the longest line length for an auto-main container under definite available space.
///
/// For rows, a growable non-scroll item with a definite `flex-basis` (such as `flex: 1 1 0`) and
/// an explicit preferred `width` contributes that width (clamped by `min`/`max` and capped at
/// `avail_main`), matching CSS Flexbox §9.9.3 and [`step_container_main_size`]. Columns keep using
/// `flex_basis` alone so an item's `height` does not inflate an auto-height column.
#[inline]
fn longest_line_definite(
    sc: &SolverScratch,
    lb: usize,
    le: usize,
    dir: crate::types::FlexDirection,
    gap: f32,
    avail_main: f32,
) -> f32 {
    if !dir.is_row() {
        return longest_line_basis(sc, lb, le, dir, gap);
    }
    sc.flex_lines[lb..le]
        .iter()
        .map(|line| {
            let slice = &sc.flex_items[line.start as usize..line.end as usize];
            let mut basis_sum = 0.0f32;
            let mut pref_sum = 0.0f32;
            for c in slice {
                let basis_len = item_basis_len(c, dir);
                basis_sum += basis_len;
                if c.flex_basis_is_definite()
                    && c.flex_grow > 0.0
                    && !c.is_scroll_container()
                    && let Some(pref) = c.size.main_axis(dir).to_option()
                {
                    let pb = (c.padding + c.border).main_axis_sum(dir);
                    let mm = c.margin.main_axis_sum(dir);
                    let min_m = c.min_size.main_axis(dir).to_option();
                    let max_m = c.max_size.main_axis(dir).to_option();
                    let base = c.flex_basis.max(pref.maybe_min(max_m));
                    pref_sum += (base.maybe_max(min_m) + mm).max(pb);
                } else {
                    pref_sum += basis_len;
                }
            }
            let gap_sum = sum_axis_gaps(gap, slice.len());
            let basis_len = basis_sum + gap_sum;
            let pref_len = pref_sum + gap_sum;
            if pref_len > basis_len {
                pref_len.min(avail_main).max(basis_len)
            } else {
                basis_len
            }
        })
        .max_by(|a, b| a.total_cmp(b))
        .unwrap_or(0.0)
}

#[inline]
fn commit_outer_main(c: &mut AlgoConstants, raw_outer: f32) {
    let dir = c.dir;
    let main_inset = c.content_box_inset.main_axis_sum(dir);
    let outer = raw_outer
        .maybe_clamp(c.min_size.main_axis(dir), c.max_size.main_axis(dir))
        .max(main_inset - c.scrollbar_gutter.main_axis(dir));
    let inner = (outer - main_inset).max(0.0);
    c.container_size.set_main_axis(dir, outer);
    c.inner_container_size.set_main_axis(dir, inner);
    c.node_inner_size.set_main_axis(dir, Some(inner));
}

#[inline]
pub(super) fn compute_flex_fraction(
    diff: f32,
    flex_grow: f32,
    flex_shrink: f32,
    inner_flex_basis: f32,
) -> f32 {
    if diff > 0.0 {
        diff / 1.0_f32.max(flex_grow)
    } else if diff < 0.0 {
        let d = 1.0_f32.max(flex_shrink) * inner_flex_basis;
        if d == 0.0 { 0.0 } else { diff / d }
    } else {
        0.0
    }
}

#[inline]
fn flex_fraction_delta(flex_grow: f32, flex_shrink: f32, inner_flex_basis: f32, ff: f32) -> f32 {
    if ff > 0.0 {
        1.0_f32.max(flex_grow) * ff
    } else if ff < 0.0 {
        1.0_f32.max(flex_shrink) * inner_flex_basis * ff
    } else {
        0.0
    }
}

pub(super) fn recompute_container_main_after_remeasure(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FlexResumeState,
) {
    let dir = s.constants.dir;
    let main_inset = s.constants.content_box_inset.main_axis_sum(dir);
    let (lb, le) = (s.line_base as usize, s.line_end as usize);
    let base_gap = solver.store.styles[s.node.0 as usize]
        .gap()
        .main_axis(dir)
        .maybe_resolve(0.0)
        .unwrap_or(0.0);
    let raw_outer = match s.available_space.main_axis(dir) {
        AvailableSpace::Definite(avail_main) => {
            let longest =
                longest_line_definite(&solver.store.scratch, lb, le, dir, base_gap, avail_main);
            let sz = longest + main_inset;
            if le - lb > 1 { sz.max(avail_main) } else { sz }
        }
        AvailableSpace::MinContent if s.constants.is_wrap => {
            longest_line_basis(&solver.store.scratch, lb, le, dir, base_gap) + main_inset
        }
        _ => {
            let sc = &mut solver.store.scratch;
            let mut main_size = 0.0f32;
            for line in &sc.flex_lines[lb..le] {
                let (ls, line_end) = (line.start as usize, line.end as usize);
                let sum: f32 = sc.flex_items[ls..line_end]
                    .iter_mut()
                    .map(|it| {
                        let sz = it.flex_basis
                            + flex_fraction_delta(
                                it.flex_grow,
                                it.flex_shrink,
                                it.inner_flex_basis,
                                it.content_flex_fraction,
                            );
                        it.outer_target_size.set_main_axis(dir, sz);
                        it.target_size.set_main_axis(dir, sz);
                        sz
                    })
                    .sum();
                main_size = main_size.max(sum + sum_axis_gaps(base_gap, line_end - ls));
            }
            main_size + main_inset
        }
    };
    commit_outer_main(&mut s.constants, raw_outer);
}

pub(super) fn step_container_main_size(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FlexResumeState,
    child_out: &mut Option<LayoutOutput>,
) -> Option<StepOutcome> {
    let c = &s.constants;
    let dir = c.dir;
    let main_axis = dir_main_axis(dir);
    let line_end = s.line_end;
    let raw = loop {
        let FlexStep::ContainerMain { li, i, main_size, waiting, pending_cross_known } = &mut s.step else {
            unreachable!()
        };
        if *li >= line_end {
            break *main_size + c.content_box_inset.main_axis_sum(dir);
        }
        let line = solver.store.scratch.flex_lines[*li as usize];
        if *i < line.end {
            let idx = *i as usize;
            let (node, style_min, style_pref, style_max, fb, fb_def, ifb, fg, fs, rmin, mm, pb, is_scroll, isz, isz_style, imin, imax, ar, aself, mc, m_auto) = {
                let it = &solver.store.scratch.flex_items[idx];
                let (isz, imin, imax) = (it.size.to_option(), it.min_size.to_option(), it.max_size.to_option());
                (it.node, imin.main_axis(dir), isz.main_axis(dir), imax.main_axis(dir),
                 it.flex_basis, it.flex_basis_is_definite(), it.inner_flex_basis, it.flex_grow, it.flex_shrink, it.resolved_minimum_main_size,
                 it.margin.main_axis_sum(dir), (it.padding + it.border).main_axis_sum(dir), it.is_scroll_container(),
                 isz, it.size_style, imin, imax, it.aspect_ratio.to_option(), it.align_self, it.margin.cross_axis_sum(dir),
                 it.margin_is_auto())
            };
            let contrib = if *waiting {
                *waiting = false;
                let measured = child_out.take().expect("container main child").size.get_abs(main_axis);
                let transferred = ar.zip(*pending_cross_known).map(|(r, cr)| if c.is_row { cr * r } else { cr / r });
                let inner = measured.maybe_max(transferred);
                if c.is_row { (inner + mm).maybe_clamp(style_min, style_max) } else { (inner.max(fb) + mm).maybe_clamp(style_min, style_max) }
            } else {
                let clamp_b = if c.is_row { Some(fb).maybe_max(style_pref) } else { Some(fb) };
                let fb_min = clamp_b.filter(|_| fs == 0.0);
                let fb_max = clamp_b.filter(|_| fg == 0.0);
                let min_m = style_min.maybe_max(fb_min).or(fb_min).unwrap_or(rmin).max(rmin);
                let max_m = style_max.maybe_min(fb_max).or(fb_max).unwrap_or(f32::INFINITY);
                match (min_m, style_pref, max_m) {
                    (mn, Some(pref), mx) if mx <= mn || mx <= pref => {
                        let pref = pref.min(mx).max(mn);
                        (if fb_def {
                            pref
                        } else {
                            pref.maybe_clamp(style_min, style_max).max(pb)
                        }) + mm
                    }
                    (mn, _, mx) if mx <= mn => {
                        (if fb_def {
                            mn
                        } else {
                            mn.maybe_clamp(style_min, style_max).max(pb)
                        }) + mm
                    }
                    _ if is_scroll => {
                        (if fb_def {
                            fb.maybe_max(style_min)
                        } else {
                            fb.maybe_clamp(style_min, style_max).max(pb)
                        }) + mm
                    }
                    (_, Some(pref), _) => {
                        let inner = pref.max(pb);
                        if c.is_row { (inner + mm).maybe_clamp(style_min, style_max) } else { (inner.max(fb) + mm).maybe_clamp(style_min, style_max) }
                    }
                    _ => {
                        let cross_parent = c.node_inner_size.cross_axis(dir);
                        let cross_avail = s.available_space
                            .cross_axis(dir)
                            .map_definite_value(|v| (cross_parent.unwrap_or(v) - mc).max(0.0))
                            .maybe_clamp(imin.cross_axis(dir), imax.cross_axis(dir));
                        let c_avail = s.available_space.with_cross_axis(dir, cross_avail);
                        let mut ckd = isz.with_main_axis(dir, None);
                        let tmin = imin.maybe_apply_aspect_ratio(ar);
                        let tmax = imax.maybe_apply_aspect_ratio(ar);
                        ckd.set_cross_axis(dir, ckd.cross_axis(dir).maybe_clamp(tmin.cross_axis(dir), tmax.cross_axis(dir)));
                        if ckd.cross_axis(dir).is_none()
                            && let Some(stretched) = stretched_cross_size(
                                c,
                                aself,
                                isz_style.cross_axis(dir),
                                m_auto,
                                mc,
                                tmin.cross_axis(dir),
                                tmax.cross_axis(dir),
                            )
                        {
                            ckd.set_cross_axis(dir, Some(stretched));
                        }
                        let slot = SlotId::from_node(node);
                        let inp = measure_input(ckd, c.node_inner_size, c_avail, SizingMode::ContentSize, main_axis.into());
                        if let Some(out) = solver.try_eval_immediate(slot, inp, s.in_whole_rows_col) {
                            let measured = out.size.get_abs(main_axis);
                            let transferred = ar.zip(ckd.cross_axis(dir)).map(|(r, cr)| if c.is_row { cr * r } else { cr / r });
                            let inner = measured.maybe_max(transferred);
                            if c.is_row { (inner + mm).maybe_clamp(style_min, style_max) } else { (inner.max(fb) + mm).maybe_clamp(style_min, style_max) }
                        } else {
                            *waiting = true;
                            *pending_cross_known = ckd.cross_axis(dir);
                            return Some(StepOutcome::PushUncachedChild { slot, input: inp, round_for_parent: s.in_whole_rows_col });
                        }
                    }
                }
            };
            solver.store.scratch.flex_items[idx].content_flex_fraction =
                compute_flex_fraction(contrib - fb, fg, fs, ifb);
            *i += 1;
        } else {
            let (ls, le) = (line.start as usize, line.end as usize);
            let sum: f32 = solver.store.scratch.flex_items[ls..le]
                .iter_mut()
                .map(|it| {
                    let dc = flex_fraction_delta(
                        it.flex_grow,
                        it.flex_shrink,
                        it.inner_flex_basis,
                        it.content_flex_fraction,
                    );
                    let sz = it.flex_basis + dc;
                    it.outer_target_size.set_main_axis(dir, sz);
                    it.target_size.set_main_axis(dir, sz);
                    sz
                })
                .sum();
            *main_size = main_size.max(sum + sum_axis_gaps(c.gap.main_axis(dir), le - ls));
            *li += 1;
            if *li < line_end {
                *i = solver.store.scratch.flex_lines[*li as usize].start;
            }
        }
    };
    commit_outer_main(&mut s.constants, raw);
    None
}
