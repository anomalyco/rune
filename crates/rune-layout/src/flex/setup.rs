//! Flex container constant computation and anonymous flex item generation.

use crate::geom::{AvailableSpace, MaybeMath, MaybeResolve, Point, Rect, ResolveOrZero, Size};
use crate::length::LengthPercentageAuto;
use crate::scratch::{
    FlexItem, OptF32, OptSize, RectAxisExt, SizeAxisExt, compute_scrollable_overflow_contribution,
    resolve_self_alignment_safety, sort_by_order_keys, wrap_is_multi_line, wrap_is_reverse,
};
use crate::solver::LayoutSolver;
use crate::solver::aspect::{ContainerCtx, resolve_flex_child_sizing};
use crate::store::{LayoutStore, SlotId, SlotMeta};
use crate::style::LayoutStyle;
use crate::solver::StepOutcome;
use crate::types::{
    AlignContent, AlignContentKeyword, AlignItems, AlignItemsKeyword, Baselines, BoxGenerationMode,
    BoxSizing, Direction, FlexWrap, JustifyContent, Layout, LayoutInput,
    LayoutOutput, OofCandidates, OofPositioningArea, Overflow, Position, SizingMode,
};

use super::fast_row::{FastChild, resolve_fast_child};
use super::{AlgoConstants, FlexBoxMetrics, resolve_normal_alignment};

/// Sentinel `fast_base` indicating a fast-path frame owns no slice in `SolverScratch::fast_children`.
pub(super) const NO_FAST_SLICE: u32 = u32::MAX;

/// Threshold below which up to 7 additions/subtractions of coordinates cannot overflow `f32`.
pub(super) const EXTREME_LAYOUT_COORD: f32 = f32::MAX * 0.125;

/// Validated container geometry shared by `try_enter_fast_col` and `try_enter_fast_row`.
#[derive(Debug, Clone, Copy)]
pub(super) struct FastContainerBox {
    pub(super) border: Rect<f32>,
    pub(super) pb_sum: Size<f32>,
    pub(super) inset: Rect<f32>,
    pub(super) inset_sum: Size<f32>,
    pub(super) scrollbar_gutter: Point<f32>,
    pub(super) sw: f32,
    pub(super) is_scroll: bool,
    pub(super) child_start: u32,
    pub(super) c_start: usize,
    pub(super) count: usize,
    pub(super) inner_w: Option<f32>,
    pub(super) inner_h: Option<f32>,
    pub(super) main_pct: Option<f32>,
    pub(super) gap: f32,
    pub(super) align_items: AlignItems,
    pub(super) justify: JustifyContent,
    pub(super) raw_min: Size<Option<f32>>,
    pub(super) raw_max: Size<Option<f32>>,
    pub(super) min_sz: Size<Option<f32>>,
    pub(super) max_sz: Size<Option<f32>>,
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
pub(super) fn cleanup_fast_slice(solver: &mut LayoutSolver<'_, '_>, fast_base: u32) {
    if fast_base != NO_FAST_SLICE {
        solver.store.scratch.note_fast_children_peak();
        debug_assert!(solver.store.scratch.fast_children.len() >= fast_base as usize);
        solver.store.scratch.fast_children.truncate(fast_base as usize);
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn resolved_fast_main(main: f32, flex_grow: f32, grow_free: f32, total_grow: f32) -> f32 {
    if flex_grow > 0.0 && grow_free.is_normal() { main + grow_free * (flex_grow / total_grow) } else { main }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn is_finite_rect(r: Rect<f32>) -> bool {
    r.left.is_finite() && r.right.is_finite() && r.top.is_finite() && r.bottom.is_finite()
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn is_finite_non_neg_rect(r: Rect<f32>) -> bool {
    is_finite_rect(r) && r.left >= 0.0 && r.right >= 0.0 && r.top >= 0.0 && r.bottom >= 0.0
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn opt_is_finite(v: Option<f32>) -> bool { v.is_none_or(f32::is_finite) }

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn size_opt_is_finite(s: Size<Option<f32>>) -> bool {
    opt_is_finite(s.width) && opt_is_finite(s.height)
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
pub(super) fn fast_child_margins_safe(fc: &FastChild, mh: f32, mv: f32) -> bool {
    fc.margin.left.abs() <= EXTREME_LAYOUT_COORD && fc.margin.right.abs() <= EXTREME_LAYOUT_COORD
        && fc.margin.top.abs() <= EXTREME_LAYOUT_COORD && fc.margin.bottom.abs() <= EXTREME_LAYOUT_COORD
        && mh.abs() <= EXTREME_LAYOUT_COORD && mv.abs() <= EXTREME_LAYOUT_COORD
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
pub(super) fn fast_child_is_extreme(fc: &FastChild, mh: f32, mv: f32, total: f32) -> bool {
    fc.main.abs() > EXTREME_LAYOUT_COORD || fc.cross.abs() > EXTREME_LAYOUT_COORD
        || total.abs() > EXTREME_LAYOUT_COORD || !fast_child_margins_safe(fc, mh, mv)
}

#[cold]
#[inline(never)]
fn append_fast_oof(src: &mut OofCandidates, cx: f32, cy: f32, dst: &mut OofCandidates) {
    let mut cands = src.take();
    cands.translate(Point { x: cx, y: cy });
    dst.append(&mut cands);
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
pub(super) fn record_fast_child(
    store: &mut LayoutStore, cs_idx: usize, order: u32, cx: f32, cy: f32, fc: &FastChild,
    lo: &mut LayoutOutput, border: Rect<f32>, is_scroll: bool,
    oof_candidates: &mut OofCandidates, overflow_rect: &mut Rect<f32>,
) -> Size<f32> {
    let size = lo.size;
    store.set_box_layout(
        cs_idx,
        &Layout {
            order, location: Point { x: cx, y: cy }, size,
            scrollable_overflow_rect: lo.scrollable_overflow_rect,
            scrollbar_size: Size {
                width: if fc.overflow.y == Overflow::Scroll { fc.scrollbar_width } else { 0.0 },
                height: if fc.overflow.x == Overflow::Scroll { fc.scrollbar_width } else { 0.0 },
            },
            border: fc.border, padding: fc.padding, margin: fc.margin,
        },
    );
    if !lo.oof_candidates.is_empty() {
        append_fast_oof(&mut lo.oof_candidates, cx, cy, oof_candidates);
    }
    *overflow_rect = overflow_rect.union(compute_scrollable_overflow_contribution(
        Point { x: cx - border.left, y: cy - border.top }, size,
        lo.scrollable_overflow_rect, fc.overflow, fc.contain, is_scroll,
    ));
    size
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
pub(super) fn fast_cross_offset(eff_inner: f32, outer_cross: f32, aself: AlignItems) -> f32 {
    let free_c = eff_inner - outer_cross;
    match resolve_self_alignment_safety(aself, free_c < 0.0) {
        AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd => free_c,
        AlignItemsKeyword::Center => free_c * 0.5,
        _ => 0.0,
    }
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
pub(super) fn finish_fast_output(
    outer_w: f32, outer_h: f32, is_scroll: bool, inset: Rect<f32>, border: Rect<f32>,
    scrollbar_gutter: Point<f32>, mut overflow_rect: Rect<f32>, first_baseline: Option<f32>,
    oof_candidates: OofCandidates,
) -> StepOutcome {
    if is_scroll {
        overflow_rect.right += inset.right - border.right - scrollbar_gutter.x;
        overflow_rect.bottom += inset.bottom - border.bottom - scrollbar_gutter.y;
    }
    let size = Size { width: outer_w, height: outer_h };
    let abs_inset = border
        + Rect { left: 0.0, right: scrollbar_gutter.x, top: 0.0, bottom: scrollbar_gutter.y };
    let mut out = LayoutOutput::from_sizes_and_baselines(size, overflow_rect, Baselines::from_first(first_baseline));
    out.oof_candidates = oof_candidates;
    out.oof_positioning_area = Some(OofPositioningArea {
        size: size - abs_inset.sum_axes(),
        offset: Point { x: abs_inset.left, y: abs_inset.top },
    });
    StepOutcome::Done(out)
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
pub(super) fn cross_pos_is_finite(
    inset_start: f32, eff_inner: f32, cross: f32, margin_start: f32, margin_end: f32, aself: AlignItems,
) -> bool {
    let outer = cross + (margin_start + margin_end);
    let free_c = eff_inner - outer;
    if !outer.is_finite() || !free_c.is_finite() { return false; }
    let off_c = match resolve_self_alignment_safety(aself, free_c < 0.0) {
        AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd => free_c,
        AlignItemsKeyword::Center => free_c * 0.5,
        _ => 0.0,
    };
    (inset_start + off_c + margin_start).is_finite()
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
pub(super) fn resolve_fast_box(
    st: &LayoutStyle, metrics: &FlexBoxMetrics, meta: SlotMeta, inputs: LayoutInput, is_col: bool,
) -> Option<FastContainerBox> {
    if st.flex_wrap() != FlexWrap::NoWrap || metrics.direction != Direction::Ltr
        || metrics.box_sizing != BoxSizing::BorderBox || metrics.has_aspect_ratio
    { return None; }
    let sw = metrics.scrollbar_width;
    let count = meta.child_len() as usize;
    let (pad, border) = (metrics.padding, metrics.border);
    if !sw.is_finite() || count == 0 || !is_finite_non_neg_rect(pad) || !is_finite_non_neg_rect(border) {
        return None;
    }
    let pb_sum = (pad + border).sum_axes();
    let ov = metrics.overflow;
    let scrollbar_gutter = ov.transpose().map(|o| if o == Overflow::Scroll { sw } else { 0.0 });
    let is_scroll = ov.x.is_scroll_container() || ov.y.is_scroll_container();
    let inset = Rect {
        left: pad.left + border.left, right: pad.right + border.right + scrollbar_gutter.x,
        top: pad.top + border.top, bottom: pad.bottom + border.bottom + scrollbar_gutter.y,
    };
    let inset_sum = inset.sum_axes();
    let known = inputs.known_dimensions;
    if !pb_sum.width.is_finite() || !pb_sum.height.is_finite()
        || !inset_sum.width.is_finite() || !inset_sum.height.is_finite()
        || !size_opt_is_finite(known)
        || known.width.is_some_and(|w| w < inset_sum.width)
        || known.height.is_some_and(|h| h < inset_sum.height)
    { return None; }
    let inner_w = known.width.map(|w| (w - inset_sum.width).max(0.0));
    let inner_h = known.height.map(|h| (h - inset_sum.height).max(0.0));
    let (inner_main, main_def, gap_lp) = if is_col {
        (inner_h, inputs.known_dimensions_are_definite.height, st.gap().height)
    } else {
        (inner_w, inputs.known_dimensions_are_definite.width, st.gap().width)
    };
    if !opt_is_finite(inner_w) || !opt_is_finite(inner_h)
        || (gap_lp.into_raw().is_percent() && inner_main.is_none())
    { return None; }
    let gap = gap_lp.resolve_or_zero(inner_main);
    let (raw_min, raw_max) = (metrics.min_size, metrics.max_size);
    if !gap.is_finite() || !size_opt_is_finite(raw_min) || !size_opt_is_finite(raw_max) { return None; }
    let justify = match st.justify_content().keyword() {
        AlignContentKeyword::Normal => JustifyContent::FLEX_START,
        _ => st.justify_content(),
    };
    let (min_sz, max_sz) =
        if inputs.sizing_mode == SizingMode::InherentSize { (raw_min, raw_max) } else { (Size::NONE, Size::NONE) };
    Some(FastContainerBox {
        border, pb_sum, inset, inset_sum, scrollbar_gutter, sw, is_scroll,
        child_start: meta.child_start, c_start: meta.child_start as usize, count, inner_w, inner_h,
        main_pct: inner_main.filter(|_| main_def), gap,
        align_items: resolve_normal_alignment(st.align_items()), justify,
        raw_min, raw_max, min_sz, max_sz,
    })
}

/// Computes `(grow_free, rem_free_main, extreme)` when a definite-main container has at least one
/// eligible growing child, matching `flexible::step_resolve_flexible_lengths` and
/// `align::distribute_remaining_free_space` bit-for-bit.
pub(super) fn finalize_fast_grow(
    store: &LayoutStore, cached: Option<(usize, usize)>, c_start: usize, count: usize,
    inner_w: Option<f32>, main_pct: Option<f32>, inner_cross: Option<f32>, eff_inner_cross: f32,
    eff_inner_main: f32, total_gap: f32, total_main: f32, total_grow: f32,
    align_items: AlignItems, is_col: bool, whole_rows: bool, mut extreme: bool,
) -> Option<(f32, f32, bool)> {
    if !total_grow.is_finite() || !total_main.is_finite() || total_main > eff_inner_main { return None; }
    let raw_free = eff_inner_main - total_main;
    let grow_free = if total_main < eff_inner_main {
        if total_grow < 1.0 { (raw_free * total_grow).min(raw_free) } else { raw_free }
    } else { 0.0 };
    if !raw_free.is_finite() || !grow_free.is_finite() { return None; }
    let mut used_items = 0.0f32;
    let mut visit = |fc: FastChild| -> bool {
        let main = resolved_fast_main(fc.main, fc.flex_grow, grow_free, total_grow);
        let mm = if is_col { fc.margin.vertical_axis_sum() } else { fc.margin.horizontal_axis_sum() };
        let outer_m = main + mm;
        if !main.is_finite() || !outer_m.is_finite() || (fc.flex_grow > 0.0 && main < fc.cpb_main) { return false; }
        used_items += outer_m;
        if main.abs() > EXTREME_LAYOUT_COORD || outer_m.abs() > EXTREME_LAYOUT_COORD
            || used_items.abs() > EXTREME_LAYOUT_COORD
        { extreme = true; }
        true
    };
    if let Some((base, len)) = cached {
        for &fc in &store.scratch.fast_children[base..base + len] {
            if !visit(fc) { return None; }
        }
    } else {
        for k in 0..count {
            let cs_idx = store.curr_children[c_start + k] as usize;
            let cs = &store.styles[cs_idx];
            if cs.box_generation_mode() == BoxGenerationMode::None { continue; }
            let fc = resolve_fast_child(
                cs, store.meta[cs_idx], inner_w, main_pct, inner_cross, Some(eff_inner_cross),
                align_items, is_col, whole_rows, false, true, false, false,
            )?;
            if !visit(fc) { return None; }
        }
    }
    let free_main = eff_inner_main - (total_gap + used_items);
    (used_items.is_finite() && free_main.is_finite()).then_some((grow_free, free_main, extreme))
}

pub(super) fn compute_constants(
    style: &LayoutStyle,
    metrics: &FlexBoxMetrics,
    known_dimensions: Size<Option<f32>>,
    known_dimensions_are_definite: Size<bool>,
    available_space: Size<AvailableSpace>,
) -> AlgoConstants {
    let dir = style.flex_direction();
    let is_row = dir.is_row();
    let is_column = dir.is_column();
    let wrap = style.flex_wrap();
    let align_items = resolve_normal_alignment(style.align_items());
    let align_content = match style.align_content() {
        AlignContent { keyword: AlignContentKeyword::Normal, .. } => AlignContent::STRETCH,
        ac => ac,
    };
    let justify_content = match style.justify_content() {
        JustifyContent { keyword: AlignContentKeyword::Normal, .. } => JustifyContent::FLEX_START,
        jc => jc,
    };
    let layout_direction = metrics.direction;
    let overflow = metrics.overflow;
    let sw = metrics.scrollbar_width;
    let scrollbar_gutter =
        overflow.transpose().map(|o| if o == Overflow::Scroll { sw } else { 0.0 });
    let is_scroll_container = overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
    let mut content_box_inset = metrics.padding + metrics.border;
    content_box_inset.bottom += scrollbar_gutter.y;
    match layout_direction {
        Direction::Ltr => content_box_inset.right += scrollbar_gutter.x,
        Direction::Rtl => content_box_inset.left += scrollbar_gutter.x,
    }
    let node_inner_size = known_dimensions.maybe_sub(content_box_inset.sum_axes());
    let known_main_size_is_definite = known_dimensions_are_definite.main_axis(dir);
    let has_definite_main_size =
        known_main_size_is_definite && known_dimensions.main_axis(dir).is_some();
    let has_definite_cross_size = known_dimensions_are_definite.cross_axis(dir)
        && known_dimensions.cross_axis(dir).is_some();
    let cross_axis_available_space_is_definite =
        has_definite_cross_size || available_space.cross_axis(dir).is_definite();
    let gap = style.gap().resolve_or_zero(node_inner_size.or(Size::ZERO.map(Some)));

    AlgoConstants {
        dir,
        layout_direction,
        is_row,
        is_column,
        is_wrap: wrap_is_multi_line(wrap),
        is_wrap_reverse: wrap_is_reverse(wrap),
        min_size: metrics.min_size,
        max_size: metrics.max_size,
        border: metrics.border,
        gap,
        content_box_inset,
        scrollbar_gutter,
        is_scroll_container,
        align_items,
        align_content,
        justify_content,
        node_outer_size: known_dimensions,
        node_inner_size,
        known_main_size_is_definite,
        has_definite_main_size,
        has_definite_cross_size,
        cross_axis_available_space_is_definite,
        container_size: Size::ZERO,
        inner_container_size: Size::ZERO,
    }
}

#[inline]
fn resolve_relative_inset(inset: Rect<Option<f32>>, c: &AlgoConstants) -> Size<f32> {
    let dir = c.dir;
    let main = if c.is_row && c.layout_direction.is_rtl() {
        inset.main_end(dir).or(inset.main_start(dir).map(|p| -p)).unwrap_or(0.0)
    } else {
        inset.main_start(dir).or(inset.main_end(dir).map(|p| -p)).unwrap_or(0.0)
    };
    let cross = if c.is_column && c.layout_direction.is_rtl() {
        inset.cross_end(dir).map(|p| -p).or(inset.cross_start(dir)).unwrap_or(0.0)
    } else {
        inset.cross_start(dir).or(inset.cross_end(dir).map(|p| -p)).unwrap_or(0.0)
    };
    Size::ZERO.with_main_axis(dir, main).with_cross_axis(dir, cross)
}

#[cold]
#[inline(never)]
fn sort_flex_items_by_order(store: &mut LayoutStore, base: usize) {
    let sc = &mut store.scratch;
    let items = &mut sc.flex_items[base..];
    if !items.is_sorted_by_key(|it| it.css_order) {
        sort_by_order_keys(
            items,
            &mut sc.order_keys,
            &mut sc.peak_order_keys,
            |it| u64::from((it.css_order as u32) ^ (1u32 << 31)),
            super::sort_flex_items_by_keys,
        );
    }
}

pub(super) fn generate_anonymous_flex_items(
    solver: &mut LayoutSolver<'_, '_>,
    node: SlotId,
    ctx: ContainerCtx,
    c: &AlgoConstants,
    in_whole_rows_col: bool,
) {
    let pct_res = if c.known_main_size_is_definite {
        c.node_inner_size
    } else {
        c.node_inner_size.with_main_axis(c.dir, None)
    };
    let m = solver.store.meta[node.0 as usize];
    let c_start = m.child_start as usize;
    let count = m.child_len() as usize;
    let base = solver.store.scratch.flex_items.len();
    solver.store.scratch.flex_items.reserve(count);
    let mut any_order = false;
    for index in 0..count {
        let child = SlotId(solver.store.curr_children[c_start + index]);
        let cs = &solver.store.styles[child.0 as usize];
        if cs.position().is_out_of_flow() || cs.box_generation_mode() == BoxGenerationMode::None {
            continue;
        }
        let parent_style = &solver.store.styles[node.0 as usize];
        let sizing = resolve_flex_child_sizing(parent_style, ctx, cs, in_whole_rows_col);
        let padding = cs.padding().resolve_or_zero(c.node_inner_size.width);
        let border = cs.border().resolve_or_zero(c.node_inner_size.width);
        let pb_sum = (padding + border).sum_axes();
        let content_box = cs.box_sizing() == BoxSizing::ContentBox;
        let adj = if content_box { pb_sum } else { Size::ZERO };
        let rel = if cs.position() == Position::Relative {
            let ins = cs.inset().zip_with_size(c.node_inner_size, |p, s| p.maybe_resolve(s));
            resolve_relative_inset(ins, c)
        } else {
            Size::ZERO
        };
        let css_order = cs.order();
        if css_order != 0 {
            any_order = true;
        }
        solver.store.scratch.flex_items.push(FlexItem {
            node: child.to_node(),
            order: index as u32,
            css_order,
            size: OptSize::from_option(sizing.size.maybe_resolve(pct_res).maybe_apply_aspect_ratio(sizing.aspect_ratio).maybe_add(adj)),
            size_style: sizing.size,
            flex_basis_style: sizing.flex_basis,
            min_size: OptSize::from_option(sizing.min_size.maybe_resolve(pct_res).maybe_add(adj)),
            max_size: OptSize::from_option(sizing.max_size.maybe_resolve(pct_res).maybe_add(adj)),
            aspect_ratio: OptF32::from_option(sizing.aspect_ratio),
            relative_inset: rel,
            margin: cs.margin().resolve_or_zero(c.node_inner_size.width),
            padding,
            border,
            align_self: resolve_normal_alignment(cs.align_self().unwrap_or(c.align_items))
                .resolve_self_relative(cs.direction(), c.layout_direction, c.is_column),
            overflow: cs.overflow(),
            contain: cs.contain(),
            flags: FlexItem::pack_flags(cs.margin().map(LengthPercentageAuto::is_auto), content_box),
            scrollbar_width: cs.scrollbar_width(),
            flex_grow: cs.flex_grow(),
            flex_shrink: cs.flex_shrink(),
            flex_basis: 0.0,
            inner_flex_basis: 0.0,
            violation: 0.0,
            resolved_minimum_main_size: 0.0,
            hypothetical_inner_size: Size::ZERO,
            hypothetical_outer_size: Size::ZERO,
            target_size: Size::ZERO,
            outer_target_size: Size::ZERO,
            content_flex_fraction: 0.0,
            baseline: 0.0,
            offset_main: 0.0,
            offset_cross: 0.0,
            oof_candidates: OofCandidates::NONE,
        });
    }
    if any_order {
        sort_flex_items_by_order(solver.store, base);
    }
}

#[inline]
pub(super) fn determine_available_space(
    known: Size<Option<f32>>,
    outer: Size<AvailableSpace>,
    c: &AlgoConstants,
) -> Size<AvailableSpace> {
    Size {
        width: match known.width {
            Some(w) => AvailableSpace::Definite((w - c.content_box_inset.horizontal_axis_sum()).max(0.0)),
            None => outer.width.maybe_sub(c.content_box_inset.horizontal_axis_sum()).maybe_max(0.0),
        },
        height: match known.height {
            Some(h) => AvailableSpace::Definite((h - c.content_box_inset.vertical_axis_sum()).max(0.0)),
            None => outer.height.maybe_sub(c.content_box_inset.vertical_axis_sum()).maybe_max(0.0),
        },
    }
}

pub(in crate::flex) fn item_known_dimension_definiteness(c: &AlgoConstants, item: &FlexItem) -> Size<bool> {
    let dir = c.dir;
    let main_def = c.has_definite_main_size || item.flex_basis_is_definite();
    let m_auto = item.margin_is_auto();
    let has_auto = m_auto.cross_start(dir) || m_auto.cross_end(dir);
    let cross_sz = item.size_style.cross_axis(dir);
    let stretched = !has_auto
        && (cross_sz.is_stretch()
            || (item.align_self.keyword == AlignItemsKeyword::Stretch && cross_sz.is_auto()));
    let cross_def = stretched || item.size.cross_axis(dir).is_some() || (!c.is_row && c.cross_axis_available_space_is_definite);
    Size { width: true, height: true }.with_main_axis(dir, main_def).with_cross_axis(dir, cross_def)
}

#[cold]
#[inline(never)]
pub(super) fn verify_fast_col_extreme(
    store: &LayoutStore,
    s: &super::fast_col::FastColResumeState,
) -> bool {
    let active_count = s.active_count as usize;
    let mut cursor_y = s.inset.top;
    let mut active_k = 0usize;
    let mut check_fc = |fc: FastChild| -> bool {
        let main = resolved_fast_main(fc.main, fc.flex_grow, s.grow_free, s.total_grow);
        let off_m = crate::scratch::compute_alignment_offset(
            s.free_main,
            active_count,
            s.gap,
            s.jmode,
            false,
            active_k == 0,
        );
        let cy = cursor_y + off_m + fc.margin.top;
        cursor_y += off_m + fc.margin.vertical_axis_sum() + main;
        active_k += 1;
        off_m.is_finite()
            && cy.is_finite()
            && cursor_y.is_finite()
            && cross_pos_is_finite(
                s.inset.left,
                s.eff_inner_w,
                fc.cross,
                fc.margin.left,
                fc.margin.right,
                fc.aself,
            )
    };
    if s.fast_base != NO_FAST_SLICE {
        let base = s.fast_base as usize;
        for &fc in &store.scratch.fast_children[base..base + active_count] {
            if !check_fc(fc) {
                return false;
            }
        }
    } else {
        let c_start = s.child_start as usize;
        for k in 0..s.count as usize {
            let cs_idx = store.curr_children[c_start + k] as usize;
            let cs = &store.styles[cs_idx];
            if cs.box_generation_mode() == BoxGenerationMode::None {
                continue;
            }
            let Some(fc) = resolve_fast_child(
                cs,
                store.meta[cs_idx],
                s.inner_w,
                s.main_pct,
                s.inner_w,
                Some(s.eff_inner_w),
                s.align_items,
                true,
                s.whole_rows,
                false,
                s.total_grow > 0.0,
                false,
                false,
            ) else {
                return false;
            };
            if !check_fc(fc) {
                return false;
            }
        }
    }
    true
}
